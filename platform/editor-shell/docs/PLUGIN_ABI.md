# Broadsword Plugin ABI v1 (Preview)

Language-neutral C99 ABI (`include/broadsword_plugin.h`) for out-of-process editor plugins loaded by `plugin_host`.

## Versioning & Growth Rules

- Every ABI struct begins with `uint32_t abi_major`, `uint32_t abi_minor`, `uint32_t struct_size`, `uint32_t reserved`.
- **Major rule:** `plugin.abi_major == host.abi_major` is strictly required. Any mismatch is refused with `abi_major_mismatch` before calling any plugin callback.
- **Minor rule:** Host and plugin with the same major and any minor are accepted; negotiated minor is `min(host.abi_minor, plugin.abi_minor)`. Features added in newer minor versions are reported unavailable when the peer has a lower minor.
- **Growth rule:** Structs only grow by appending new fields at the end; `struct_size` must be at least the minimum size required for the reported minor version.
- **Zero/garbage rejection:** `abi_major == 0` or `struct_size == 0` is refused with `invalid_header`.

## Entry Point & Threading

- Exported symbol: `int32_t bs_plugin_entry(const BsHostV1 *host, BsPluginV1 *out)` returning `0` on success.
- Single-threaded callback rule: `plugin_host` drives `describe`, `call`, `free_buf`, and `shutdown` sequentially from a single thread.
- ID ownership rule: IDs use `<vendor>.<plugin>.<name>` namespacing; the first owner of a mode, panel kind, or tool ID retains ownership, and duplicate claims are refused with `id_owned`.

## Error Codes

- `0`: `BS_OK`
- `-1`: `BS_ERR_INVALID_ARG`
- `-2`: `BS_ERR_ABI_MAJOR_MISMATCH`
- `-3`: `BS_ERR_STRUCT_TOO_SMALL`
- `-4`: `BS_ERR_INVALID_HEADER`
- `-5`: `BS_ERR_INTERNAL`

## Frozen x86_64 Windows Struct Layouts

### `BsBuf`
- Size: `24` bytes, Align: `8` bytes
- `ptr`: offset `0`
- `len`: offset `8`
- `cap`: offset `16`

### `BsHostV1`
- Size: `40` bytes, Align: `8` bytes
- `abi_major`: offset `0`
- `abi_minor`: offset `4`
- `struct_size`: offset `8`
- `reserved`: offset `12`
- `ctx`: offset `16`
- `send`: offset `24`
- `log`: offset `32`

### `BsPluginV1`
- Size: `56` bytes, Align: `8` bytes
- `abi_major`: offset `0`
- `abi_minor`: offset `4`
- `struct_size`: offset `8`
- `reserved`: offset `12`
- `ctx`: offset `16`
- `describe`: offset `24`
- `call`: offset `32`
- `free_buf`: offset `40`
- `shutdown`: offset `48`
