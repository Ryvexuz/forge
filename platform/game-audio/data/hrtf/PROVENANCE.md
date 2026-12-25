# SADIE II (Subject D2 — KEMAR) Derived HRTF Dataset Provenance

## Upstream Source

- **Dataset:** SADIE II Database (Spatial Audio for Domestic Interactive Entertainment), Audio Lab, Department of Electronic Engineering, University of York, UK (Cal Armstrong, Lewis Thresh, Gavin Kearney)
- **Associated Open-Access Paper:** C. Armstrong, L. Thresh, D. Murphy, and G. Kearney, *"A Perceptual Evaluation of Individual and Non-Individual HRTFs: A Case Study of the SADIE II Database,"* Applied Sciences, 8(11), 2029 (2018), DOI: `10.3390/app8112029`
- **Official Database Page:** `https://www.york.ac.uk/sadie-project/database.html`
- **Upstream Archive URL:** `https://zenodo.org/records/12092466/files/D2_HRIR_SOFA.zip?download=1`
- **Zenodo Record / DOI:** `https://zenodo.org/records/12092466` (`10.5281/zenodo.12092466`)
- **Upstream Version:** `2-2` (`SOFA` file `DateModified: 2024-02-08 11:16:47`, `Version: 2.1`, `SOFAConventions: SimpleFreeFieldHRIR 1.0`)
- **Subject:** `D2` (KEMAR dummy head, Genelec 8010 loudspeakers at 1.2 m radius, diffuse-field equalized, 8,802 measured positions)

## Cryptographic Hashes

| Artifact | Size (bytes) | Hash |
| --- | ---: | --- |
| Upstream `D2_HRIR_SOFA.zip` | 38,042,020 | MD5 `f555491d1b6b1a108bb4d26b63ad84a4` (matches Zenodo record `12092466`)<br>SHA-256 `2561af2c09688c95f3909303cd2ac51cb8c15abb574903f17f635e1376cbce94` |
| Extracted `D2_HRIR_SOFA/D2_48K_24bit_256tap_FIR_SOFA.sofa` | 36,310,650 | SHA-256 `bb4f3d4126e686f438c4dcd8c11541e62393c0d90db1da6f17d1dd13d01c8ef7` |
| Committed derived `sadie2_d2_kemar_48k.hrtf` | 127,612 | SHA-256 `6d50c38c41c4b135c706d6f74a27d9bac0c238802708a5093cca278688a5b483` |

## Derivation Summary

`sadie2_d2_kemar_48k.hrtf` is deterministically derived from `D2_48K_24bit_256tap_FIR_SOFA.sofa` (48,000 Hz, 256-tap measured FIR HRIRs) by [`derive_sadie2_hrtf.py`](./derive_sadie2_hrtf.py):

1. **Grid subsampling:** Regular 13-elevation × 19-azimuth symmetric half-sphere grid:
   - Elevations: `-90°, -75°, -60°, -45°, -30°, -15°, 0°, +15°, +30°, +45°, +60°, +75°, +90°`
   - Azimuths (SOFA convention, `+az` = left): `0°, 10°, 20°, ..., 180°` (247 unique grid points; right hemisphere is mirrored by swapping ears and negating ITD).
2. **Left/right symmetrization:** For each `(az, el)` and its mirror `((360 - az) % 360, el)`, ipsilateral and contralateral magnitude spectra are averaged (`0.5 * (|H_L(az)| + |H_R(360-az)|)` and `0.5 * (|H_R(az)| + |H_L(360-az)|)`), and the poles / median plane (`az ∈ {0°, 180°}`, `|el| = 90°`) average both ears with `ITD = 0.0` so static microphone-capsule mismatch (~1 dB) does not bias front/center sources.
3. **Minimum-phase decomposition + separate ITD:**
   - Each symmetrized magnitude spectrum is converted to a 64-tap minimum-phase HRIR via 2048-point real-cepstrum reconstruction (retaining `>= 99.66%` of measured energy and `<= 0.013 dB` broadband ILD error, with a 4-sample cosine end taper) so bilinear interpolation between directions never causes phase cancellation or comb filtering.
   - Interaural time difference (ITD, in fractional samples at 48 kHz) is estimated separately from the original measured linear-phase HRIR pairs via 16×-oversampled cross-correlation low-pass weighted below 2.5 kHz, averaged across symmetric pairs (`0.5 * (ITD(az) - ITD(360-az))`), and stored as **excess ITD** (`max(0, ITD_measured - ITD_minphase(h_ipsi, h_contra))`) so that combining the minimum-phase HRIR pair with the separate fractional delay line reproduces the exact measured physical arrival-time difference without double-counting intrinsic minimum-phase head-shadow group delay.

## Exact License Text at Source

The SADIE II Database is licensed under the **Apache License, Version 2.0** (full verbatim text in [`LICENSE.txt`](./LICENSE.txt)).

Exact copyright and licence notice published on `https://www.york.ac.uk/sadie-project/database.html`:

> Copyright 2018, University of York. Licensed under the Apache License, Version 2.0 (the "License"); You may not use this database except in compliance with the License. You may obtain a copy of the License [at http://www.apache.org/licenses/LICENSE-2.0].
>
> Unless required by applicable law or agreed to in writing, software distributed under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied. See the License for the specific language governing permissions and limitations under the License.
>
> All measurements are Copyright University of York. The University of York makes no representation or warranties with respect to the contents hereof and specifically disclaim any implied warranties or merchantability or fitness for any particular purpose.

Exact `License` attribute embedded in `D2_48K_24bit_256tap_FIR_SOFA.sofa`:

> Copyright 2018, University of York, Licensed under the Apache License, Version 2.0 (the "License"); you may not use this file except in compliance with the License. You may obtain a copy of the License at http://www.apache.org/licenses/LICENSE-2.0 Unless required by applicable law or agreed to in writing, software distributed under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied. See the License for the specific language governing permissions and limitations under the License.
