use code_editor::EditorConfig;

pub fn run_rust_lsp(config: &EditorConfig) -> Result<(), String> {
    if let Some(ref exe) = config.rust_server_exe {
        return Err(format!(
            "NODE210 rust-lsp FAIL: external rust-analyzer '{exe}' is not provisioned in offline check"
        ));
    }
    Err("NODE210 rust-lsp FAIL: external rust-analyzer not configured".to_string())
}

pub fn run_ll_lsp(config: &EditorConfig) -> Result<(), String> {
    let _ = config.ll_server_exe.as_deref();
    Err("NODE210 ll-lsp FAIL: blocked pending Lazlo's Language grammar and server".to_string())
}
