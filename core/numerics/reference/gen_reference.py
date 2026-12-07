#!/usr/bin/env python3
"""Deterministic reference fixture generator for `core/numerics`.

Generates and verifies 7 `.ref` fixture files under `tests/fixtures/ref/`:
  dense, decomp, sparse, fft, ode, ad, optim

Uses NumPy (LAPACK/FFT) and mpmath (50-digit arbitrary precision).
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path
from typing import Dict, List, Tuple

import mpmath as mp
import numpy as np

mp.mp.dps = 50

CRATE_ROOT = Path(__file__).resolve().parent.parent
REF_DIR = CRATE_ROOT / "tests" / "fixtures" / "ref"
AREAS = ("dense", "decomp", "sparse", "fft", "ode", "ad", "optim")


def fmt_f(x: float) -> str:
    val = float(x)
    if val == 0.0:
        val = 0.0
    return repr(val)


def fmt_vec(vals) -> str:
    return " ".join(fmt_f(v) for v in vals)


def fmt_mat(mat: np.ndarray) -> str:
    return fmt_vec(mat.reshape(-1))


def provenance_header(area: str, cases: int) -> List[str]:
    return [
        "format=1",
        f"area={area}",
        "generator=reference/gen_reference.py",
        f"python={sys.version.split()[0]}",
        f"numpy={np.__version__}",
        f"mpmath={mp.__version__}",
        f"cases={cases}",
        "",
    ]


def build_case(case_id: str, fields: List[Tuple[str, str]]) -> List[str]:
    lines = [f"[case {case_id}]"]
    for k, v in fields:
        lines.append(f"{k}={v}")
    lines.append("")
    return lines


def gen_dense() -> str:
    cases = []

    def add_solve_case(case_id: str, a: np.ndarray, b: np.ndarray, spd: bool) -> None:
        x = np.linalg.solve(a, b)
        a_inv = np.linalg.inv(a)
        det = float(np.linalg.det(a))
        cond_2 = float(np.linalg.cond(a, 2))
        cond_inf = float(np.linalg.cond(a, np.inf))
        cases.append(
            (
                case_id,
                [
                    ("kind", "solve"),
                    ("rows", str(a.shape[0])),
                    ("cols", str(a.shape[1])),
                    ("spd", "1" if spd else "0"),
                    ("cond_2", fmt_f(cond_2)),
                    ("cond_inf", fmt_f(cond_inf)),
                    ("det", fmt_f(det)),
                    ("a", fmt_mat(a)),
                    ("b", fmt_vec(b)),
                    ("x", fmt_vec(x)),
                    ("a_inv", fmt_mat(a_inv)),
                ],
            )
        )

    h4 = np.array([[1.0 / (i + j + 1) for j in range(4)] for i in range(4)], dtype=np.float64)
    add_solve_case("hilbert_4", h4, np.array([1.0, -0.5, 0.25, 2.0]), spd=True)

    h6 = np.array([[1.0 / (i + j + 1) for j in range(6)] for i in range(6)], dtype=np.float64)
    add_solve_case("hilbert_6", h6, np.array([1.0, 2.0, -1.0, 0.5, -0.25, 1.5]), spd=True)

    ns4 = np.array(
        [
            [0.0, 2.0, -1.0, 3.0],
            [1.0, -1.0, 2.0, 0.5],
            [3.0, 1.0, 0.0, -2.0],
            [-2.0, 4.0, 3.0, 1.0],
        ],
        dtype=np.float64,
    )
    add_solve_case("nonsymmetric_pivoting_4", ns4, np.array([5.0, -2.0, 4.0, 7.0]), spd=False)

    perm5 = np.array(
        [
            [0.0, 0.0, 1.0, 0.0, 2.0],
            [0.0, 3.0, 0.0, -1.0, 0.0],
            [4.0, 0.0, 1.0, 0.0, 0.0],
            [0.0, 2.0, 0.0, 5.0, -1.0],
            [-1.0, 0.0, 2.0, 1.0, 3.0],
        ],
        dtype=np.float64,
    )
    add_solve_case("permutation_sign_5", perm5, np.array([1.0, 2.0, 3.0, -1.0, 4.0]), spd=False)

    trid8 = np.diag([4.0] * 8) + np.diag([-1.0] * 7, 1) + np.diag([-1.0] * 7, -1)
    add_solve_case(
        "spd_tridiag_8",
        trid8,
        np.array([1.0, 2.0, 3.0, 4.0, -1.0, -2.0, 0.5, 1.5]),
        spd=True,
    )

    scaled3 = 1e-8 * np.array(
        [[2.0, -1.0, 0.5], [1.0, 3.0, -2.0], [-0.5, 2.0, 4.0]], dtype=np.float64
    )
    add_solve_case("scaled_tiny_3", scaled3, np.array([1e-8, -2e-8, 3e-8]), spd=False)

    lines = provenance_header("dense", len(cases))
    for cid, fields in cases:
        lines.extend(build_case(cid, fields))
    return "\n".join(lines)


def gen_decomp() -> str:
    cases = []

    def add_chol(cid: str, a: np.ndarray) -> None:
        l = np.linalg.cholesky(a)
        cases.append(
            (
                cid,
                [
                    ("kind", "chol"),
                    ("rows", str(a.shape[0])),
                    ("cols", str(a.shape[1])),
                    ("cond_2", fmt_f(np.linalg.cond(a, 2))),
                    ("a", fmt_mat(a)),
                    ("l", fmt_mat(l)),
                ],
            )
        )

    m4 = np.array(
        [
            [2.0, -1.0, 0.5, 0.0],
            [0.5, 1.5, -0.5, 1.0],
            [-1.0, 0.0, 2.5, -0.5],
            [0.25, -0.5, 1.0, 2.0],
        ],
        dtype=np.float64,
    )
    add_chol("chol_spd_4", m4.T @ m4 + np.eye(4))

    h5 = np.array([[1.0 / (i + j + 1) for j in range(5)] for i in range(5)], dtype=np.float64)
    add_chol("chol_hilbert_5", h5)

    def add_eigh(cid: str, a: np.ndarray) -> None:
        evals = np.linalg.eigvalsh(a)
        cases.append(
            (
                cid,
                [
                    ("kind", "eigh"),
                    ("rows", str(a.shape[0])),
                    ("cols", str(a.shape[1])),
                    ("cond_2", fmt_f(np.linalg.cond(a, 2))),
                    ("a", fmt_mat(a)),
                    ("evals", fmt_vec(evals)),
                ],
            )
        )

    sym4 = np.array(
        [
            [4.0, 1.0, -2.0, 0.5],
            [1.0, 3.0, 0.5, -1.0],
            [-2.0, 0.5, 5.0, 1.5],
            [0.5, -1.0, 1.5, 2.0],
        ],
        dtype=np.float64,
    )
    add_eigh("eigh_sym_4", sym4)

    u = np.array([1.0, 2.0, -1.0, 2.0], dtype=np.float64)
    q_hh = np.eye(4) - 2.0 * np.outer(u, u) / float(u @ u)
    sym_rep = q_hh @ np.diag([1.0, 2.0, 2.0, 5.0]) @ q_hh.T
    sym_rep = 0.5 * (sym_rep + sym_rep.T)
    add_eigh("eigh_repeated_4", sym_rep)

    def add_svd(cid: str, a: np.ndarray, rank: int) -> None:
        s = np.linalg.svd(a, compute_uv=False)
        cond_2 = float(s[0] / s[rank - 1]) if rank > 0 and s[rank - 1] > 0 else 1.0
        cases.append(
            (
                cid,
                [
                    ("kind", "svd"),
                    ("rows", str(a.shape[0])),
                    ("cols", str(a.shape[1])),
                    ("rank", str(rank)),
                    ("cond_2", fmt_f(cond_2)),
                    ("a", fmt_mat(a)),
                    ("sigma", fmt_vec(s)),
                ],
            )
        )

    sq4 = np.array(
        [
            [3.0, -1.0, 2.0, 0.5],
            [1.0, 4.0, -0.5, 2.0],
            [-2.0, 1.0, 3.5, -1.5],
            [0.5, -2.0, 1.0, 2.5],
        ],
        dtype=np.float64,
    )
    add_svd("svd_square_4", sq4, 4)

    tall63 = np.array(
        [
            [math.sin(0.7 * (i + 1) * (j + 1)) + (1.5 if i == j else 0.0) for j in range(3)]
            for i in range(6)
        ],
        dtype=np.float64,
    )
    add_svd("svd_tall_6x3", tall63, 3)

    wide36 = tall63.T.copy()
    wide36[0, 5] += 0.75
    add_svd("svd_wide_3x6", wide36, 3)

    b_rank = np.array(
        [[1.0, 0.5], [-2.0, 1.0], [0.5, -1.5], [3.0, 2.0], [-1.0, -0.5]], dtype=np.float64
    )
    c_rank = np.array([[2.0, -1.0, 0.5, 1.5], [-1.0, 3.0, 2.0, -0.5]], dtype=np.float64)
    rd54 = b_rank @ c_rank
    add_svd("svd_rank_deficient_5x4", rd54, 2)

    def add_lstsq(
        cid: str, a: np.ndarray, b: np.ndarray, rcond: float, full_rank: bool
    ) -> None:
        rcond_arg = None if rcond < 0.0 else rcond
        x, _, rank, s = np.linalg.lstsq(a, b, rcond=rcond_arg)
        res_norm = float(np.linalg.norm(a @ x - b, 2))
        x_norm = float(np.linalg.norm(x, 2))
        cond_2 = float(s[0] / s[rank - 1]) if rank > 0 else 1.0
        cases.append(
            (
                cid,
                [
                    ("kind", "lstsq"),
                    ("rows", str(a.shape[0])),
                    ("cols", str(a.shape[1])),
                    ("full_rank", "1" if full_rank else "0"),
                    ("rcond", fmt_f(rcond)),
                    ("cond_2", fmt_f(cond_2)),
                    ("a", fmt_mat(a)),
                    ("b", fmt_vec(b)),
                    ("x", fmt_vec(x)),
                    ("res_norm", fmt_f(res_norm)),
                    ("x_norm", fmt_f(x_norm)),
                ],
            )
        )

    b6 = np.array([1.2, -0.5, 2.3, 0.7, -1.1, 3.0], dtype=np.float64)
    add_lstsq("lstsq_overdetermined_6x3", tall63, b6, -1.0, True)

    b5 = np.array([1.0, 2.0, -1.5, 0.5, 3.0], dtype=np.float64)
    add_lstsq("lstsq_rank_deficient_5x4", rd54, b5, 1e-12, False)

    b3 = np.array([2.0, -1.0, 1.5], dtype=np.float64)
    add_lstsq("lstsq_underdetermined_3x5", rd54[:3, :].T[:3, :] if False else wide36[:, :5], b3, 1e-12, False)

    lines = provenance_header("decomp", len(cases))
    for cid, fields in cases:
        lines.extend(build_case(cid, fields))
    return "\n".join(lines)


def gen_sparse() -> str:
    cases = []

    def add_sparse_case(
        cid: str,
        n: int,
        triplets: List[Tuple[int, int, float]],
        x_true: np.ndarray,
        solver: str,
    ) -> None:
        a = np.zeros((n, n), dtype=np.float64)
        for r, c, v in triplets:
            a[r, c] += v
        b = a @ x_true
        x_ref = np.linalg.solve(a, b)
        y_spmv = a @ x_true
        cond_2 = float(np.linalg.cond(a, 2))
        cond_inf = float(np.linalg.cond(a, np.inf))
        trip_str = " ".join(f"{r}:{c}:{fmt_f(v)}" for r, c, v in triplets)
        cases.append(
            (
                cid,
                [
                    ("solver", solver),
                    ("n", str(n)),
                    ("cond_2", fmt_f(cond_2)),
                    ("cond_inf", fmt_f(cond_inf)),
                    ("triplets", trip_str),
                    ("x_true", fmt_vec(x_true)),
                    ("b", fmt_vec(b)),
                    ("x_ref", fmt_vec(x_ref)),
                    ("y_spmv", fmt_vec(y_spmv)),
                ],
            )
        )

    # 1. 1D Poisson 16x16
    t_p1 = []
    for i in range(16):
        t_p1.append((i, i, 2.0))
        if i + 1 < 16:
            t_p1.append((i, i + 1, -1.0))
            t_p1.append((i + 1, i, -1.0))
    add_sparse_case(
        "poisson_1d_16",
        16,
        t_p1,
        np.array([math.sin(0.3 * (i + 1)) for i in range(16)], dtype=np.float64),
        "cg",
    )

    # 2. 2D 4x4 grid Laplacian (16x16 SPD)
    t_p2 = []
    for r in range(4):
        for c in range(4):
            idx = r * 4 + c
            t_p2.append((idx, idx, 4.0))
            if r + 1 < 4:
                nidx = (r + 1) * 4 + c
                t_p2.append((idx, nidx, -1.0))
                t_p2.append((nidx, idx, -1.0))
            if c + 1 < 4:
                nidx = r * 4 + (c + 1)
                t_p2.append((idx, nidx, -1.0))
                t_p2.append((nidx, idx, -1.0))
    add_sparse_case(
        "poisson_2d_grid_16",
        16,
        t_p2,
        np.array([((i % 5) - 2) * 0.5 + 0.25 for i in range(16)], dtype=np.float64),
        "cg",
    )

    # 3. Weighted SPD graph with duplicate triplets (tests triplet summing)
    t_dup = []
    for i in range(12):
        t_dup.append((i, i, 3.0))
        t_dup.append((i, i, 1.5))  # duplicate diagonal
        if i + 1 < 12:
            t_dup.append((i, i + 1, -0.5))
            t_dup.append((i, i + 1, -0.25))
            t_dup.append((i + 1, i, -0.75))
        if i + 3 < 12:
            t_dup.append((i, i + 3, -0.4))
            t_dup.append((i + 3, i, -0.4))
    add_sparse_case(
        "weighted_spd_graph_12",
        12,
        t_dup,
        np.array([1.0 / (i + 1) for i in range(12)], dtype=np.float64),
        "cg",
    )

    # 4. Non-symmetric convection-diffusion 12x12
    t_cd = []
    for i in range(12):
        t_cd.append((i, i, 4.0))
        if i + 1 < 12:
            t_cd.append((i, i + 1, -0.5))
            t_cd.append((i + 1, i, -1.5))
    add_sparse_case(
        "convection_diffusion_12",
        12,
        t_cd,
        np.array([(-1.0) ** i * (i + 1) * 0.25 for i in range(12)], dtype=np.float64),
        "bicgstab",
    )

    # 5. General non-symmetric 8x8 sparse
    t_ns = [
        (0, 0, 5.0), (0, 1, 1.0), (0, 4, -0.5),
        (1, 0, -2.0), (1, 1, 6.0), (1, 2, 1.5),
        (2, 1, -1.0), (2, 2, 5.5), (2, 3, 0.8), (2, 6, -0.4),
        (3, 2, -1.5), (3, 3, 7.0), (3, 4, 1.2),
        (4, 0, 0.6), (4, 3, -0.9), (4, 4, 6.5), (4, 5, -1.1),
        (5, 4, 1.4), (5, 5, 5.0), (5, 6, -0.7),
        (6, 2, 0.5), (6, 5, -1.3), (6, 6, 6.0), (6, 7, 1.0),
        (7, 6, -1.8), (7, 7, 5.5),
    ]
    add_sparse_case(
        "nonsym_sparse_8",
        8,
        t_ns,
        np.array([1.0, -2.0, 3.0, -0.5, 1.5, -1.0, 2.5, -1.5], dtype=np.float64),
        "bicgstab",
    )

    lines = provenance_header("sparse", len(cases))
    for cid, fields in cases:
        lines.extend(build_case(cid, fields))
    return "\n".join(lines)


def gen_fft() -> str:
    cases = []

    def add_fft_case(cid: str, sig: np.ndarray) -> None:
        spec = np.fft.fft(sig)
        recon = np.fft.ifft(spec)
        cases.append(
            (
                cid,
                [
                    ("n", str(len(sig))),
                    ("in_re", fmt_vec(sig.real)),
                    ("in_im", fmt_vec(sig.imag)),
                    ("fft_re", fmt_vec(spec.real)),
                    ("fft_im", fmt_vec(spec.imag)),
                    ("ifft_re", fmt_vec(recon.real)),
                    ("ifft_im", fmt_vec(recon.imag)),
                ],
            )
        )

    s1 = np.zeros(8, dtype=np.complex128)
    s1[0] = 1.0 + 0.0j
    add_fft_case("impulse_8", s1)

    s2 = np.zeros(16, dtype=np.complex128)
    s2[3] = 2.5 - 1.25j
    add_fft_case("shifted_impulse_16", s2)

    k32 = np.arange(32, dtype=np.float64) / 32.0
    s3 = (
        np.cos(2.0 * np.pi * 3.0 * k32)
        + 0.5 * np.sin(2.0 * np.pi * 7.0 * k32)
        - 0.25 * np.cos(2.0 * np.pi * 11.0 * k32)
    ).astype(np.complex128)
    add_fft_case("multi_tone_real_32", s3)

    k64 = np.arange(64, dtype=np.float64) / 64.0
    s4 = np.exp(1j * (2.0 * np.pi * (2.0 * k64 + 6.0 * k64 * k64))) + 0.3 * np.sin(
        2.0 * np.pi * 9.0 * k64
    )
    add_fft_case("complex_chirp_64", s4)

    # Hermitian-symmetric time signal via deterministic complex spectrum
    k16 = np.arange(16, dtype=np.float64) / 16.0
    s5 = (1.5 * np.cos(2.0 * np.pi * 2.0 * k16) - 0.7 * np.sin(2.0 * np.pi * 5.0 * k16)).astype(
        np.complex128
    )
    add_fft_case("hermitian_sym_16", s5)

    lines = provenance_header("fft", len(cases))
    for cid, fields in cases:
        lines.extend(build_case(cid, fields))
    return "\n".join(lines)


def gen_ode() -> str:
    cases = []

    def add_ode_case(
        cid: str,
        solver: str,
        t0: float,
        t1: float,
        y0: List[float],
        y_ref: List[float],
        steps: int,
    ) -> None:
        cases.append(
            (
                cid,
                [
                    ("solver", solver),
                    ("t0", fmt_f(t0)),
                    ("t1", fmt_f(t1)),
                    ("steps", str(steps)),
                    ("y0", fmt_vec(y0)),
                    ("y_ref", fmt_vec(y_ref)),
                ],
            )
        )

    # 1. Exponential decay: y' = -2.5 * y
    y_exp = float(mp.mpf("3.0") * mp.exp(mp.mpf("-2.5") * mp.mpf("1.5")))
    add_ode_case("exp_decay", "rk4_rk45_be", 0.0, 1.5, [3.0], [y_exp], 300)

    # 2. Harmonic oscillator: y'' = -4*y -> omega = 2, y(0) = [1.5, -0.5]
    t1_ho = 2.0 * mp.pi
    c2 = mp.cos(mp.mpf("2") * t1_ho)
    s2 = mp.sin(mp.mpf("2") * t1_ho)
    y_ho = [
        float(mp.mpf("1.5") * c2 - mp.mpf("0.25") * s2),
        float(mp.mpf("-3.0") * s2 - mp.mpf("0.5") * c2),
    ]
    add_ode_case("harmonic_oscillator", "rk4_rk45", 0.0, float(t1_ho), [1.5, -0.5], y_ho, 400)

    # 3. Linear coupled 2D via mpmath matrix exponential
    a_coup = mp.matrix([[mp.mpf("-0.5"), mp.mpf("1.2")], [mp.mpf("-0.8"), mp.mpf("-0.3")]])
    y0_coup = mp.matrix([[mp.mpf("2.0")], [mp.mpf("-1.0")]])
    y_coup = mp.expm(a_coup * mp.mpf("2.0")) * y0_coup
    add_ode_case(
        "linear_coupled_2d",
        "rk4_rk45",
        0.0,
        2.0,
        [2.0, -1.0],
        [float(y_coup[0, 0]), float(y_coup[1, 0])],
        400,
    )

    # 4. Stiff linear 2D system via mpmath matrix exponential
    a_stiff = mp.matrix([[mp.mpf("-1000.0"), mp.mpf("1.0")], [mp.mpf("0.0"), mp.mpf("-0.5")]])
    y0_stiff = mp.matrix([[mp.mpf("1.0")], [mp.mpf("1.0")]])
    y_stiff = mp.expm(a_stiff * mp.mpf("0.2")) * y0_stiff
    add_ode_case(
        "stiff_linear_2d",
        "be_rk45",
        0.0,
        0.2,
        [1.0, 1.0],
        [float(y_stiff[0, 0]), float(y_stiff[1, 0])],
        200,
    )

    # 5. Nonlinear Lotka-Volterra solved with mpmath.odefun at 50 digits
    lv_sol = mp.odefun(
        lambda t, y: [
            mp.mpf("1.5") * y[0] - y[0] * y[1],
            -mp.mpf("3.0") * y[1] + y[0] * y[1],
        ],
        mp.mpf("0.0"),
        [mp.mpf("2.0"), mp.mpf("1.0")],
        tol=mp.mpf("1e-30"),
    )
    y_lv = lv_sol(mp.mpf("2.0"))
    add_ode_case(
        "lotka_volterra",
        "rk45",
        0.0,
        2.0,
        [2.0, 1.0],
        [float(y_lv[0]), float(y_lv[1])],
        1,
    )

    lines = provenance_header("ode", len(cases))
    for cid, fields in cases:
        lines.extend(build_case(cid, fields))
    return "\n".join(lines)


def gen_ad() -> str:
    cases = []

    # 1. poly_trig_1d: x^3 * sin(x) + exp(-0.5 * x) / (1 + x^2) at x = 1.3
    x1 = mp.mpf("1.3")
    f1 = lambda x: x**3 * mp.sin(x) + mp.exp(mp.mpf("-0.5") * x) / (1 + x**2)
    val1 = f1(x1)
    d1 = mp.diff(f1, x1)
    cases.append(
        (
            "poly_trig_1d",
            [
                ("kind", "grad"),
                ("x", fmt_vec([float(x1)])),
                ("val", fmt_f(val1)),
                ("grad", fmt_vec([float(d1)])),
            ],
        )
    )

    # 2. rosenbrock_2d: (1 - x)^2 + 100 * (y - x^2)^2 at (-1.2, 1.0)
    rx, ry = mp.mpf("-1.2"), mp.mpf("1.0")
    val2 = (1 - rx) ** 2 + 100 * (ry - rx**2) ** 2
    gx2 = -2 * (1 - rx) - 400 * rx * (ry - rx**2)
    gy2 = 200 * (ry - rx**2)
    cases.append(
        (
            "rosenbrock_2d",
            [
                ("kind", "grad"),
                ("x", fmt_vec([float(rx), float(ry)])),
                ("val", fmt_f(val2)),
                ("grad", fmt_vec([float(gx2), float(gy2)])),
            ],
        )
    )

    # 3. log_sum_exp_3d: ln(sum exp(x_i)) + sqrt(sum x_i^2) at (0.5, -1.2, 2.1)
    xs3 = [mp.mpf("0.5"), mp.mpf("-1.2"), mp.mpf("2.1")]
    exps = [mp.exp(v) for v in xs3]
    sum_exp = sum(exps)
    norm3 = mp.sqrt(sum(v**2 for v in xs3))
    val3 = mp.log(sum_exp) + norm3
    grad3 = [exps[i] / sum_exp + xs3[i] / norm3 for i in range(3)]
    cases.append(
        (
            "log_sum_exp_3d",
            [
                ("kind", "grad"),
                ("x", fmt_vec([float(v) for v in xs3])),
                ("val", fmt_f(val3)),
                ("grad", fmt_vec([float(g) for g in grad3])),
            ],
        )
    )

    # 4. pow_transcendental_2d: x^2.5 * cos(y) - ln(x + y) / sqrt(x) at (2.0, 0.75)
    px, py = mp.mpf("2.0"), mp.mpf("0.75")
    f4 = lambda a, b: a ** mp.mpf("2.5") * mp.cos(b) - mp.log(a + b) / mp.sqrt(a)
    val4 = f4(px, py)
    gx4 = mp.diff(lambda a: f4(a, py), px)
    gy4 = mp.diff(lambda b: f4(px, b), py)
    cases.append(
        (
            "pow_transcendental_2d",
            [
                ("kind", "grad"),
                ("x", fmt_vec([float(px), float(py)])),
                ("val", fmt_f(val4)),
                ("grad", fmt_vec([float(gx4), float(gy4)])),
            ],
        )
    )

    # 5. jacobian_3to2: F(x0, x1, x2) = [x0*exp(x1) + sin(x2), x0^2 - cos(x1*x2)]
    jx = [mp.mpf("1.1"), mp.mpf("-0.4"), mp.mpf("0.8")]
    f5_0 = jx[0] * mp.exp(jx[1]) + mp.sin(jx[2])
    f5_1 = jx[0] ** 2 - mp.cos(jx[1] * jx[2])
    jac5 = [
        mp.exp(jx[1]),
        jx[0] * mp.exp(jx[1]),
        mp.cos(jx[2]),
        2 * jx[0],
        jx[2] * mp.sin(jx[1] * jx[2]),
        jx[1] * mp.sin(jx[1] * jx[2]),
    ]
    cases.append(
        (
            "jacobian_3to2",
            [
                ("kind", "jac"),
                ("rows", "2"),
                ("cols", "3"),
                ("x", fmt_vec([float(v) for v in jx])),
                ("val", fmt_vec([float(f5_0), float(f5_1)])),
                ("jac", fmt_vec([float(v) for v in jac5])),
            ],
        )
    )

    lines = provenance_header("ad", len(cases))
    for cid, fields in cases:
        lines.extend(build_case(cid, fields))
    return "\n".join(lines)


def gen_optim() -> str:
    cases = []

    # 1. brent_cos_minus_x: cos(x) - x = 0 on [0, 1]
    r1 = mp.findroot(lambda x: mp.cos(x) - x, mp.mpf("0.7"))
    cases.append(
        (
            "brent_cos_minus_x",
            [
                ("kind", "brent"),
                ("a", fmt_f(0.0)),
                ("b", fmt_f(1.0)),
                ("x_ref", fmt_f(r1)),
            ],
        )
    )

    # 2. brent_poly_exp: x^3 - 2*x - 5 = 0 on [2, 3]
    r2 = mp.findroot(lambda x: x**3 - 2 * x - 5, mp.mpf("2.1"))
    cases.append(
        (
            "brent_poly_exp",
            [
                ("kind", "brent"),
                ("a", fmt_f(2.0)),
                ("b", fmt_f(3.0)),
                ("x_ref", fmt_f(r2)),
            ],
        )
    )

    # 3. newton_2d_circle_line: x^2 + y^2 - 5 = 0, x - y - 1 = 0 -> (2, 1)
    cases.append(
        (
            "newton_2d_circle_line",
            [
                ("kind", "newton"),
                ("x0", fmt_vec([3.0, 0.5])),
                ("x_ref", fmt_vec([2.0, 1.0])),
            ],
        )
    )

    # 4. newton_3d_trig: [x+y+z-3, x^2+y^2+z^2-5, exp(x)+y-z-1] = 0
    sol4 = mp.findroot(
        [
            lambda x, y, z: x + y + z - 3,
            lambda x, y, z: x**2 + y**2 + z**2 - 5,
            lambda x, y, z: mp.exp(x) + y - z - 1,
        ],
        (mp.mpf("0.1"), mp.mpf("1.2"), mp.mpf("1.8")),
        tol=mp.mpf("1e-35"),
    )
    cases.append(
        (
            "newton_3d_trig",
            [
                ("kind", "newton"),
                ("x0", fmt_vec([0.1, 1.2, 1.8])),
                ("x_ref", fmt_vec([float(sol4[0]), float(sol4[1]), float(sol4[2])])),
            ],
        )
    )

    # 5. lm_exp_decay_fit: y = a * exp(-b * t) with exact (2.5, 0.8)
    ts5 = [0.0, 0.5, 1.0, 1.5, 2.0, 3.0]
    ys5 = [float(mp.mpf("2.5") * mp.exp(-mp.mpf("0.8") * mp.mpf(str(t)))) for t in ts5]
    cases.append(
        (
            "lm_exp_decay_fit",
            [
                ("kind", "lm"),
                ("ts", fmt_vec(ts5)),
                ("ys", fmt_vec(ys5)),
                ("x0", fmt_vec([1.0, 0.2])),
                ("x_ref", fmt_vec([2.5, 0.8])),
                ("cost_ref", fmt_f(0.0)),
            ],
        )
    )

    # 6. lm_nonzero_residual_fit: y = a * exp(-b * t) + c on perturbed data
    ts6 = [0.0, 0.5, 1.0, 1.5, 2.0, 3.0]
    ys6 = [3.1, 2.2, 1.65, 1.35, 1.12, 0.95]
    t_mp = [mp.mpf(str(t)) for t in ts6]
    y_mp = [mp.mpf(str(y)) for y in ys6]

    def grad_cost(a, b, c):
        g0 = mp.mpf(0)
        g1 = mp.mpf(0)
        g2 = mp.mpf(0)
        for ti, yi in zip(t_mp, y_mp):
            ei = mp.exp(-b * ti)
            ri = a * ei + c - yi
            g0 += ri * ei
            g1 += ri * (-a * ti * ei)
            g2 += ri
        return [g0, g1, g2]

    sol6 = mp.findroot(
        [
            lambda a, b, c: grad_cost(a, b, c)[0],
            lambda a, b, c: grad_cost(a, b, c)[1],
            lambda a, b, c: grad_cost(a, b, c)[2],
        ],
        (mp.mpf("2.4"), mp.mpf("0.7"), mp.mpf("0.7")),
        tol=mp.mpf("1e-35"),
    )
    a6, b6, c6 = sol6[0], sol6[1], sol6[2]
    cost6 = mp.mpf("0.5") * sum((a6 * mp.exp(-b6 * ti) + c6 - yi) ** 2 for ti, yi in zip(t_mp, y_mp))
    cases.append(
        (
            "lm_nonzero_residual_fit",
            [
                ("kind", "lm"),
                ("ts", fmt_vec(ts6)),
                ("ys", fmt_vec(ys6)),
                ("x0", fmt_vec([2.0, 0.5, 0.5])),
                ("x_ref", fmt_vec([float(a6), float(b6), float(c6)])),
                ("cost_ref", fmt_f(cost6)),
            ],
        )
    )

    lines = provenance_header("optim", len(cases))
    for cid, fields in cases:
        lines.extend(build_case(cid, fields))
    return "\n".join(lines)


GENERATORS = {
    "dense": gen_dense,
    "decomp": gen_decomp,
    "sparse": gen_sparse,
    "fft": gen_fft,
    "ode": gen_ode,
    "ad": gen_ad,
    "optim": gen_optim,
}


def render_all() -> Dict[str, bytes]:
    return {area: GENERATORS[area]().encode("utf-8") for area in AREAS}


def main(argv: List[str]) -> int:
    parser = argparse.ArgumentParser(description="Generate or check numerics .ref fixtures.")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--generate", action="store_true", help="Write all .ref fixtures.")
    group.add_argument("--check", action="store_true", help="Verify committed .ref fixtures match.")
    args = parser.parse_args(argv)

    rendered = render_all()

    if args.generate:
        REF_DIR.mkdir(parents=True, exist_ok=True)
        for area, payload in rendered.items():
            path = REF_DIR / f"{area}.ref"
            path.write_bytes(payload)
        print(f"gen_reference: wrote files={len(rendered)} dir={REF_DIR}")
        return 0

    identical = 0
    mismatches = []
    for area, expected_bytes in rendered.items():
        path = REF_DIR / f"{area}.ref"
        if not path.is_file():
            mismatches.append(f"{area}.ref: missing")
            continue
        actual_bytes = path.read_bytes()
        if actual_bytes == expected_bytes:
            identical += 1
        else:
            mismatches.append(
                f"{area}.ref: byte mismatch (expected {len(expected_bytes)} bytes, got {len(actual_bytes)} bytes)"
            )

    if mismatches:
        for msg in mismatches:
            print(f"gen_reference: FAIL {msg}", file=sys.stderr)
        return 1

    print(f"gen_reference: ok files={len(rendered)} identical={identical}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
