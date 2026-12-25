#!/usr/bin/env python3
"""Deterministically derives `sadie2_d2_kemar_48k.hrtf` from the official SADIE II D2
(KEMAR, 48 kHz, 24-bit, 256-tap FIR) SOFA file (Apache License, Version 2.0).

Usage:
    python3 derive_sadie2_hrtf.py /path/to/D2_48K_24bit_256tap_FIR_SOFA.sofa \
        [output_path]

Requires only Python 3 standard library + NumPy (parses HDF5 v2 chunked/shuffled/deflated
NetCDF4 SOFA datasets directly with no h5py/netCDF4 dependency).
"""

import hashlib
import os
import struct
import sys
import zlib
import numpy as np

TAPS = 64
ELEVATIONS = [-90.0, -75.0, -60.0, -45.0, -30.0, -15.0, 0.0, 15.0, 30.0, 45.0, 60.0, 75.0, 90.0]
AZIMUTHS = [float(a) for a in range(0, 181, 10)]  # 0..=180 deg in 10-deg steps (19 points)


def parse_ohdr(buf: bytes, addr: int):
    flags = buf[addr + 5]
    pos = addr + 6
    if flags & 0x20:
        pos += 16
    if flags & 0x10:
        pos += 4
    chunk_sz_len = 1 << (flags & 0x03)
    chunk_sz = int.from_bytes(buf[pos : pos + chunk_sz_len], "little")
    pos += chunk_sz_len
    msgs = []

    def parse_chunk(start: int, end: int):
        q = start
        while q + 4 <= end:
            mtype = buf[q]
            msz = struct.unpack_from("<H", buf, q + 1)[0]
            q += 4
            if flags & 0x04:
                q += 2
            mdata = buf[q : q + msz]
            q += msz
            if mtype == 0x10:
                c_addr, c_len = struct.unpack_from("<QQ", mdata, 0)
                if buf[c_addr : c_addr + 4] == b"OCHK":
                    parse_chunk(c_addr + 4, c_addr + c_len - 4)
            else:
                msgs.append((mtype, mdata))

    parse_chunk(pos, pos + chunk_sz)
    return msgs


def parse_filters(mdata: bytes):
    ver, nfilt = mdata[0], mdata[1]
    pos = 8 if ver == 1 else 2
    fids = []
    for _ in range(nfilt):
        fid = struct.unpack_from("<H", mdata, pos)[0]
        pos += 2
        nlen = 0
        if ver == 1 or fid >= 256:
            nlen = struct.unpack_from("<H", mdata, pos)[0]
            pos += 2
        nparams = struct.unpack_from("<H", mdata, pos + 2)[0]
        pos += 4
        if nlen > 0:
            pos += ((nlen + 7) & ~7) if ver == 1 else nlen
        params = struct.unpack_from(f"<{nparams}I", mdata, pos)
        pos += nparams * 4
        if ver == 1 and (nparams & 1):
            pos += 4
        fids.append((fid, params))
    return fids


def read_chunked_f64(buf: bytes, name: str) -> np.ndarray:
    idx = buf.find(name.encode("ascii"))
    if idx < 0:
        raise RuntimeError(f"dataset {name!r} not found in SOFA file")
    ohdr_addr = struct.unpack_from("<Q", buf, idx + len(name))[0]
    msgs = parse_ohdr(buf, ohdr_addr)
    dims = chunk_dims = btree_addr = None
    filters = []
    for mtype, mdata in msgs:
        if mtype == 0x01:
            ver, ndims = mdata[0], mdata[1]
            dims = struct.unpack_from(f"<{ndims}Q", mdata, 8 if ver == 1 else 4)
        elif mtype == 0x08:
            nd_plus_1 = mdata[2]
            btree_addr = struct.unpack_from("<Q", mdata, 3)[0]
            chunk_dims = struct.unpack_from(f"<{nd_plus_1 - 1}I", mdata, 11)
        elif mtype == 0x0B:
            filters = parse_filters(mdata)
    out = np.zeros(dims, dtype=np.float64)
    nd = len(dims)

    def walk_tree(addr: int):
        node_level = buf[addr + 5]
        entries = struct.unpack_from("<H", buf, addr + 6)[0]
        pos = addr + 24
        key_sz = 4 + 4 + (nd + 1) * 8
        for _ in range(entries):
            c_bytes, filter_mask = struct.unpack_from("<II", buf, pos)
            coords = struct.unpack_from(f"<{nd + 1}Q", buf, pos + 8)
            pos += key_sz
            child_addr = struct.unpack_from("<Q", buf, pos)[0]
            pos += 8
            if node_level == 0:
                raw = buf[child_addr : child_addr + c_bytes]
                for fi in range(len(filters) - 1, -1, -1):
                    if (filter_mask & (1 << fi)) != 0:
                        continue
                    fid, fparams = filters[fi]
                    if fid == 1:
                        raw = zlib.decompress(raw)
                    elif fid == 2:
                        w = fparams[0]
                        raw = (
                            np.frombuffer(raw, dtype=np.uint8)
                            .reshape(w, len(raw) // w)
                            .T.copy()
                            .tobytes()
                        )
                    else:
                        raise RuntimeError(f"unsupported HDF5 filter id {fid}")
                c_arr = np.frombuffer(raw, dtype="<f8").reshape(chunk_dims)
                slices = tuple(
                    slice(coords[d], min(coords[d] + chunk_dims[d], dims[d]))
                    for d in range(nd)
                )
                src_slices = tuple(
                    slice(0, min(chunk_dims[d], dims[d] - coords[d])) for d in range(nd)
                )
                out[slices] = c_arr[src_slices]
            else:
                walk_tree(child_addr)

    walk_tree(btree_addr)
    return out


def min_phase_from_mag(mag: np.ndarray, taps: int = TAPS, n_fft: int = 2048) -> np.ndarray:
    log_mag = np.log(np.maximum(mag, 1e-7))
    cep = np.fft.irfft(log_mag, n_fft)
    w = np.zeros(n_fft)
    w[0] = 1.0
    w[1 : n_fft // 2] = 2.0
    w[n_fft // 2] = 1.0
    spec = np.exp(np.fft.rfft(cep * w, n_fft))
    h = np.fft.irfft(spec, n_fft)[:taps]
    taper = 0.5 * (1.0 + np.cos(np.pi * np.arange(1, 5) / 5.0))
    h[-4:] *= taper
    return h.astype(np.float32)


def estimate_itd_samples(l_ir: np.ndarray, r_ir: np.ndarray, sr: float = 48000.0) -> float:
    n = 2048
    L = np.fft.rfft(l_ir, n)
    R = np.fft.rfft(r_ir, n)
    freqs = np.fft.rfftfreq(n, 1.0 / sr)
    w = 1.0 / (1.0 + (freqs / 2500.0) ** 4)
    xc_spec = (R * np.conj(L)) * (w * w)
    up = 16
    xc_pad = np.zeros((n * up) // 2 + 1, dtype=np.complex128)
    xc_pad[: len(xc_spec)] = xc_spec
    xc = np.fft.irfft(xc_pad, n * up)
    max_lag = int(round(0.0012 * sr * up))
    pos_part = xc[: max_lag + 1]
    neg_part = xc[-max_lag:]
    best_p = int(np.argmax(pos_part))
    best_n = int(np.argmax(neg_part))
    if pos_part[best_p] >= neg_part[best_n]:
        return best_p / up
    return (best_n - max_lag) / up


def main():
    if len(sys.argv) < 2:
        print(f"Usage: {sys.argv[0]} <D2_48K_24bit_256tap_FIR_SOFA.sofa> [out.hrtf]", file=sys.stderr)
        sys.exit(2)
    sofa_path = sys.argv[1]
    out_path = (
        sys.argv[2]
        if len(sys.argv) >= 3
        else os.path.join(os.path.dirname(os.path.abspath(__file__)), "sadie2_d2_kemar_48k.hrtf")
    )

    with open(sofa_path, "rb") as f:
        buf = f.read()

    sr = int(round(read_chunked_f64(buf, "Data.SamplingRate")[0]))
    if sr != 48000:
        raise RuntimeError(f"expected 48000 Hz SOFA file, got {sr}")
    sp = read_chunked_f64(buf, "SourcePosition")
    ir = read_chunked_f64(buf, "Data.IR")

    def find_idx(az: float, el: float) -> int:
        if abs(el) > 89.5:
            matches = np.where(np.abs(sp[:, 1] - el) < 0.1)[0]
        else:
            matches = np.where(
                (np.abs(sp[:, 0] - (az % 360.0)) < 0.05) & (np.abs(sp[:, 1] - el) < 0.05)
            )[0]
        if len(matches) == 0:
            raise RuntimeError(f"missing SOFA grid point (az={az}, el={el})")
        return int(matches[0])

    out_bytes = bytearray()
    out_bytes += struct.pack(
        "<8sIHHHH12s",
        b"FGHRIR01",
        sr,
        TAPS,
        len(ELEVATIONS),
        len(AZIMUTHS),
        1,
        b"\x00" * 12,
    )
    for e in ELEVATIONS:
        out_bytes += struct.pack("<f", e)
    for a in AZIMUTHS:
        out_bytes += struct.pack("<f", a)

    for el in ELEVATIONS:
        for az in AZIMUTHS:
            i1 = find_idx(az, el)
            az_m = (360.0 - az) % 360.0
            i2 = find_idx(az_m, el)
            mag_ipsi = 0.5 * (
                np.abs(np.fft.rfft(ir[i1, 0], 2048)) + np.abs(np.fft.rfft(ir[i2, 1], 2048))
            )
            mag_contra = 0.5 * (
                np.abs(np.fft.rfft(ir[i1, 1], 2048)) + np.abs(np.fft.rfft(ir[i2, 0], 2048))
            )
            if abs(el) > 89.5 or az == 0.0 or az == 180.0:
                avg_mag = 0.5 * (mag_ipsi + mag_contra)
                mag_ipsi = avg_mag
                mag_contra = avg_mag
            h_ipsi = min_phase_from_mag(mag_ipsi, TAPS)
            h_contra = min_phase_from_mag(mag_contra, TAPS)
            if abs(el) > 89.5 or az == 0.0 or az == 180.0:
                itd_excess = 0.0
            else:
                itd1 = estimate_itd_samples(ir[i1, 0], ir[i1, 1], sr)
                itd2 = estimate_itd_samples(ir[i2, 0], ir[i2, 1], sr)
                itd_measured = max(0.0, 0.5 * (itd1 - itd2))
                # Subtract the intrinsic minimum-phase group delay already present between
                # `h_ipsi` and `h_contra` so total rendered ITD equals `itd_measured` exactly.
                itd_mp = estimate_itd_samples(h_ipsi.astype(np.float64), h_contra.astype(np.float64), sr)
                itd_excess = max(0.0, itd_measured - itd_mp)
            out_bytes += struct.pack("<f", float(itd_excess))
            out_bytes += h_ipsi.tobytes()
            out_bytes += h_contra.tobytes()

    with open(out_path, "wb") as f:
        f.write(out_bytes)
    print(f"Wrote {out_path} ({len(out_bytes)} bytes), SHA-256={hashlib.sha256(out_bytes).hexdigest()}")


if __name__ == "__main__":
    main()
