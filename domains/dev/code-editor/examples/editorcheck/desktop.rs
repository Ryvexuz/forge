use code_editor::EditorConfig;

pub fn run(config: &EditorConfig) -> Result<(), String> {
    if let Some(ref exe) = config.host_exe {
        return Err(format!(
            "NODE210 desktop FAIL: external 1.4/1.5 host '{exe}' is not provisioned in headless check"
        ));
    }
    Err("NODE210 desktop FAIL: external 1.4/1.5 host not configured".to_string())
}
