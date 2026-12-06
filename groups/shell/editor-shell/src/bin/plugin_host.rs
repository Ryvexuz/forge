//! Out-of-process C ABI plugin host executable (`plugin_host <dll_path>`).
//! Relays length-prefixed panel protocol frames over stdin/stdout pipes (zero `unsafe`).

use editor_shell::plugin_abi::{BS_ERR_INTERNAL, BS_OK};
use editor_shell::plugin_dll::{DllError, LoadedPlugin};
use std::io::{self, Read, Write};
use std::path::Path;

const CMD_HOST_CALL: u8 = 1;
const CMD_SHUTDOWN: u8 = 2;

const RESP_DESCRIBE_OK: u8 = 10;
const RESP_CALL_OK: u8 = 11;
const RESP_SIDEBAND_SEND: u8 = 12;
const RESP_REFUSED: u8 = 13;
const RESP_ERROR: u8 = 14;

fn write_frame(out: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    out.write_all(&[kind])?;
    out.write_all(&(payload.len() as u32).to_le_bytes())?;
    out.write_all(payload)?;
    out.flush()
}

fn read_frame(inp: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut hdr = [0u8; 5];
    match inp.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let kind = hdr[0];
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > 4 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame payload exceeds 4 MiB limit",
        ));
    }
    let mut payload = vec![0u8; len];
    inp.read_exact(&mut payload)?;
    Ok(Some((kind, payload)))
}

fn on_plugin_send(bytes: &[u8]) -> i32 {
    let mut stdout = io::stdout().lock();
    if write_frame(&mut stdout, RESP_SIDEBAND_SEND, bytes).is_err() {
        return BS_ERR_INTERNAL;
    }
    BS_OK
}

fn on_plugin_log(level: u32, msg: &str) {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "[plugin log {level}] {msg}");
}

fn main() {
    let mut args = std::env::args_os();
    let _exe = args.next();
    let Some(dll_arg) = args.next() else {
        eprintln!("usage: plugin_host <dll_path>");
        std::process::exit(2);
    };

    let dll_path = Path::new(&dll_arg);
    let plugin = match LoadedPlugin::load(dll_path, on_plugin_send, on_plugin_log) {
        Ok(p) => p,
        Err(DllError::Abi(abi_err)) => {
            let msg = format!("{}:{}", abi_err.code_str(), abi_err);
            let mut stdout = io::stdout().lock();
            let _ = write_frame(&mut stdout, RESP_REFUSED, msg.as_bytes());
            std::process::exit(10);
        }
        Err(err) => {
            let msg = err.to_string();
            let mut stdout = io::stdout().lock();
            let _ = write_frame(&mut stdout, RESP_ERROR, msg.as_bytes());
            std::process::exit(11);
        }
    };

    match plugin.describe() {
        Ok(desc_bytes) => {
            let mut stdout = io::stdout().lock();
            if write_frame(&mut stdout, RESP_DESCRIBE_OK, &desc_bytes).is_err() {
                std::process::exit(12);
            }
        }
        Err(err) => {
            let msg = err.to_string();
            let mut stdout = io::stdout().lock();
            let _ = write_frame(&mut stdout, RESP_ERROR, msg.as_bytes());
            std::process::exit(13);
        }
    }

    let mut stdin = io::stdin().lock();
    while let Ok(Some((kind, payload))) = read_frame(&mut stdin) {
        match kind {
            CMD_SHUTDOWN => break,
            CMD_HOST_CALL => match plugin.call(&payload) {
                Ok(reply) => {
                    let mut stdout = io::stdout().lock();
                    if write_frame(&mut stdout, RESP_CALL_OK, &reply).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    let mut stdout = io::stdout().lock();
                    let _ = write_frame(&mut stdout, RESP_ERROR, msg.as_bytes());
                    break;
                }
            },
            _ => {
                let mut stdout = io::stdout().lock();
                let _ = write_frame(&mut stdout, RESP_ERROR, b"unknown host frame kind");
                break;
            }
        }
    }
}
