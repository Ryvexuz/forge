use code_editor::{
    EditorConfig, EditorError, JsonValue, LspEvent, LspPosition, LspSession, LspWireDecoder,
    PositionEncoding, TextBuffer, buffer_pos_to_lsp, encode_lsp_message, lsp_pos_to_buffer,
};
use std::collections::BTreeMap;
#[cfg(any(windows, unix))]
use {
    code_editor::ChildSupervisor,
    std::process::Command,
    std::time::{Duration, Instant},
};

fn make_response(id: i64, result: JsonValue) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("jsonrpc".to_string(), JsonValue::String("2.0".to_string()));
    m.insert("id".to_string(), JsonValue::Integer(id));
    m.insert("result".to_string(), result);
    JsonValue::Object(m)
}

#[test]
fn lsp_hostile_streams_and_versions() {
    let cfg = EditorConfig::default();

    // 1. Wire framing: byte-by-byte split + coalesced frames + case-insensitive headers
    let msg1 = make_response(1, JsonValue::Bool(true));
    let msg2 = make_response(2, JsonValue::String("ok".to_string()));
    let mut wire = Vec::new();
    let b1 = msg1.to_json_string().unwrap();
    wire.extend_from_slice(
        format!(
            "content-type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n{}",
            b1.len(),
            b1
        )
        .as_bytes(),
    );
    wire.extend_from_slice(&encode_lsp_message(&msg2).unwrap());

    let mut dec = LspWireDecoder::new(cfg.header_bytes, cfg.message_bytes);
    let mut decoded = Vec::new();
    for byte in &wire {
        decoded.extend(dec.feed_json(std::slice::from_ref(byte), cfg.json_depth).unwrap());
    }
    dec.finish().unwrap();
    assert_eq!(decoded, vec![msg1.clone(), msg2.clone()]);

    // Coalesced single feed
    let mut dec2 = LspWireDecoder::new(cfg.header_bytes, cfg.message_bytes);
    let coalesced = dec2.feed_json(&wire, cfg.json_depth).unwrap();
    dec2.finish().unwrap();
    assert_eq!(coalesced, vec![msg1, msg2]);

    // Hostile wire cases
    let mut d = LspWireDecoder::new(64, 128);
    assert!(matches!(
        d.feed_raw(&[b'A'; 65]),
        Err(EditorError::LspFramingError(_))
    ));
    let mut d = LspWireDecoder::new(512, 16);
    assert!(matches!(
        d.feed_raw(b"Content-Length: 17\r\n\r\n"),
        Err(EditorError::LspFramingError(_))
    ));
    let mut d = LspWireDecoder::new(512, 1024);
    assert!(matches!(
        d.feed_raw(b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}"),
        Err(EditorError::LspFramingError(_))
    ));
    let mut d = LspWireDecoder::new(512, 1024);
    assert!(matches!(
        d.feed_raw(b"Content-Length: -5\r\n\r\n"),
        Err(EditorError::LspFramingError(_))
    ));
    let mut d = LspWireDecoder::new(512, 1024);
    assert!(matches!(
        d.feed_raw(b"Content-Length: 0\r\n\r\n"),
        Err(EditorError::LspFramingError(_))
    ));
    let mut d = LspWireDecoder::new(512, 1024);
    assert!(matches!(
        d.feed_raw(b"Content-Length: 99999999999999999999999999\r\n\r\n"),
        Err(EditorError::LspFramingError(_))
    ));
    let mut d = LspWireDecoder::new(512, 1024);
    assert!(matches!(
        d.feed_raw(b"Content-Type: text/plain\r\n\r\n{}"),
        Err(EditorError::LspFramingError(_))
    ));
    let mut d = LspWireDecoder::new(512, 1024);
    d.feed_raw(b"Content-Length: 10\r\n\r\n{\"a\"").unwrap();
    assert!(matches!(d.finish(), Err(EditorError::LspFramingError(_))));

    // 2. Hostile JSON: duplicate keys, depth, trailing bytes, unpaired surrogates, valid surrogate pair
    assert!(matches!(
        JsonValue::parse("{\"a\":1,\"a\":2}", 1024, 16),
        Err(EditorError::JsonError(_))
    ));
    assert!(matches!(
        JsonValue::parse("[[[1]]]", 1024, 2),
        Err(EditorError::JsonError(_))
    ));
    assert!(matches!(
        JsonValue::parse("{} trailing", 1024, 16),
        Err(EditorError::JsonError(_))
    ));
    assert!(matches!(
        JsonValue::parse("\"\\uD83E\"", 1024, 16),
        Err(EditorError::JsonError(_))
    ));
    assert!(matches!(
        JsonValue::parse("\"\\uDD80\"", 1024, 16),
        Err(EditorError::JsonError(_))
    ));
    let crab = JsonValue::parse("\"\\uD83E\\uDD80\"", 1024, 16).unwrap();
    assert_eq!(crab.as_str(), Some("🦀"));

    // 3. Session correlation, unsupported position encoding, cancellation, version races, UTF-16 surrogates
    let mut bad_sess = LspSession::new();
    let (init_id, _) = bad_sess.begin_initialize(None);
    let mut caps = BTreeMap::new();
    caps.insert(
        "positionEncoding".to_string(),
        JsonValue::String("utf-32".to_string()),
    );
    let mut init_res = BTreeMap::new();
    init_res.insert("capabilities".to_string(), JsonValue::Object(caps));
    assert!(matches!(
        bad_sess.handle_message(&make_response(init_id, JsonValue::Object(init_res))),
        Err(EditorError::ProtocolError(_))
    ));

    let mut sess = LspSession::new();
    let (init_id, _) = sess.begin_initialize(Some("file:///workspace"));
    let mut caps = BTreeMap::new();
    caps.insert(
        "positionEncoding".to_string(),
        JsonValue::String("utf-16".to_string()),
    );
    let mut init_res = BTreeMap::new();
    init_res.insert("capabilities".to_string(), JsonValue::Object(caps));
    sess.handle_message(&make_response(init_id, JsonValue::Object(init_res)))
        .unwrap();
    assert_eq!(sess.encoding(), PositionEncoding::Utf16);

    // Unsolicited wrong ID rejected
    assert!(matches!(
        sess.handle_message(&make_response(999, JsonValue::Null)),
        Err(EditorError::ProtocolError(_))
    ));

    // UTF-16 surrogate position mapping
    let text_v1 = "let s = \"🦀\";\nfn target() {}";
    let buf_v1 = TextBuffer::from_str(text_v1);
    let after_crab_byte = text_v1.find("\";").unwrap();
    let lsp_pos = buffer_pos_to_lsp(&buf_v1, after_crab_byte, PositionEncoding::Utf16).unwrap();
    assert_eq!(lsp_pos, LspPosition { line: 0, character: 11 });
    assert_eq!(
        lsp_pos_to_buffer(&buf_v1, lsp_pos, PositionEncoding::Utf16).unwrap(),
        after_crab_byte
    );
    // Mid-surrogate column 10 splits '🦀' -> rejected!
    assert!(matches!(
        lsp_pos_to_buffer(&buf_v1, LspPosition { line: 0, character: 10 }, PositionEncoding::Utf16),
        Err(EditorError::InvalidEncoding(_))
    ));

    let uri = "file:///workspace/main.rs";
    sess.did_open(uri, "rust", 1, text_v1).unwrap();

    // Cancelled request late reply is ignored
    let (comp_id, _) = sess.begin_completion(uri, LspPosition { line: 0, character: 2 }).unwrap();
    sess.cancel_request(comp_id).unwrap();
    let ev = sess
        .handle_message(&make_response(comp_id, JsonValue::Array(Vec::new())))
        .unwrap();
    assert!(matches!(ev, LspEvent::CancelledIgnored { .. }));

    // Stale pre-edit definition response rejected after didChange increments version
    let (def_id, _) = sess
        .begin_definition(uri, LspPosition { line: 1, character: 3 })
        .unwrap();
    let text_v2 = "let s = \"🦀\";\n\nfn target() {}";
    sess.did_change(uri, 2, text_v2).unwrap();

    let mut loc = BTreeMap::new();
    loc.insert("uri".to_string(), JsonValue::String(uri.to_string()));
    let mut start = BTreeMap::new();
    start.insert("line".to_string(), JsonValue::Integer(1));
    start.insert("character".to_string(), JsonValue::Integer(3));
    let mut end = BTreeMap::new();
    end.insert("line".to_string(), JsonValue::Integer(1));
    end.insert("character".to_string(), JsonValue::Integer(9));
    let mut range = BTreeMap::new();
    range.insert("start".to_string(), JsonValue::Object(start));
    range.insert("end".to_string(), JsonValue::Object(end));
    loc.insert("range".to_string(), JsonValue::Object(range));
    let stale_loc = JsonValue::Object(loc);

    assert!(matches!(
        sess.handle_message(&make_response(def_id, stale_loc.clone())),
        Err(EditorError::ProtocolError(_))
    ));

    // Empty definition result rejected
    let buf_v2 = TextBuffer::from_str(text_v2);
    assert!(matches!(
        sess.resolve_definition_range(&buf_v2, &JsonValue::Null, uri, 2),
        Err(EditorError::ProtocolError(_))
    ));
    assert!(matches!(
        sess.resolve_definition_range(&buf_v2, &JsonValue::Array(Vec::new()), uri, 2),
        Err(EditorError::ProtocolError(_))
    ));

    // 4. Real spawned child + grandchild pipe-holder terminated on timeout without hanging!
    #[cfg(windows)]
    {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping -n 31 127.0.0.1 >nul"]);
        let start_t = Instant::now();
        let mut sup = ChildSupervisor::spawn(cmd, &cfg).unwrap();
        let res = sup.recv_message(Duration::from_millis(150));
        assert!(
            matches!(res, Err(EditorError::Timeout(_))),
            "expected Timeout, got {res:?}"
        );
        drop(sup);
        let elapsed = start_t.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "Job Object must kill grandchild pipe holder rapidly without waiting 30s (took {elapsed:?})"
        );
    }
    #[cfg(unix)]
    {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 30 & wait"]);
        let start_t = Instant::now();
        let mut sup = ChildSupervisor::spawn(cmd, &cfg).unwrap();
        let res = sup.recv_message(Duration::from_millis(150));
        assert!(
            matches!(res, Err(EditorError::Timeout(_))),
            "expected Timeout, got {res:?}"
        );
        drop(sup);
        let elapsed = start_t.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "ProcessContainment must kill grandchild pipe holder rapidly without waiting 30s (took {elapsed:?})"
        );
    }

    // 5. Real spawned child process performing valid framed initialize + shutdown over OS pipes
    #[cfg(windows)]
    {
        let mut cmd = Command::new("powershell");
        cmd.args([
            "-NoProfile",
            "-Command",
            concat!(
                "$b1 = '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{\"positionEncoding\":\"utf-8\"}}}';",
                "$b2 = '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":null}';",
                "$out = [Console]::OpenStandardOutput();",
                "$s1 = [Text.Encoding]::UTF8.GetBytes(\"Content-Length: $($b1.Length)`r`n`r`n$b1\");",
                "$s2 = [Text.Encoding]::UTF8.GetBytes(\"Content-Length: $($b2.Length)`r`n`r`n$b2\");",
                "$out.Write($s1, 0, $s1.Length); $out.Flush();",
                "$out.Write($s2, 0, $s2.Length); $out.Flush();",
                "Start-Sleep -Milliseconds 100"
            ),
        ]);
        let mut sup = ChildSupervisor::spawn(cmd, &cfg).unwrap();
        let mut live_sess = LspSession::new();
        let (init_id, init_req) = live_sess.begin_initialize(None);
        sup.send_message(&init_req).unwrap();
        let _ = sup
            .recv_response(&mut live_sess, init_id, Duration::from_secs(15))
            .unwrap();
        assert_eq!(live_sess.encoding(), PositionEncoding::Utf8);
        sup.shutdown_and_wait(&mut live_sess, Duration::from_secs(10))
            .unwrap();
    }
    #[cfg(unix)]
    {
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            concat!(
                "set -eu\n",
                "cr=$(printf '\\r')\n",
                "read_frame() {\n",
                "  len=\n",
                "  while IFS= read -r line; do\n",
                "    line=${line%\"$cr\"}\n",
                "    [ -z \"$line\" ] && break\n",
                "    case \"$line\" in\n",
                "      Content-Length:*) len=${line#Content-Length:}; len=${len#\"${len%%[! \t]*}\"} ;;\n",
                "    esac\n",
                "  done\n",
                "  [ -n \"$len\" ] || exit 11\n",
                "  body=$(dd bs=1 count=\"$len\" 2>/dev/null)\n",
                "  [ \"${#body}\" -eq \"$len\" ] || exit 12\n",
                "}\n",
                "send_frame() {\n",
                "  printf 'Content-Length: %d\\r\\n\\r\\n%s' \"${#1}\" \"$1\"\n",
                "}\n",
                "read_frame\n",
                "case \"$body\" in *'\"method\":\"initialize\"'*) ;; *) exit 21 ;; esac\n",
                "case \"$body\" in *'\"id\":1'*) ;; *) exit 22 ;; esac\n",
                "send_frame '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{\"positionEncoding\":\"utf-8\"}}}'\n",
                "read_frame\n",
                "case \"$body\" in *'\"method\":\"shutdown\"'*) ;; *) exit 23 ;; esac\n",
                "case \"$body\" in *'\"id\":2'*) ;; *) exit 24 ;; esac\n",
                "send_frame '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":null}'\n",
                "read_frame\n",
                "case \"$body\" in *'\"method\":\"exit\"'*) ;; *) exit 25 ;; esac\n",
            ),
        ]);
        let mut sup = ChildSupervisor::spawn(cmd, &cfg).unwrap();
        let mut live_sess = LspSession::new();
        let (init_id, init_req) = live_sess.begin_initialize(None);
        sup.send_message(&init_req).unwrap();
        let _ = sup
            .recv_response(&mut live_sess, init_id, Duration::from_secs(15))
            .unwrap();
        assert_eq!(live_sess.encoding(), PositionEncoding::Utf8);
        sup.shutdown_and_wait(&mut live_sess, Duration::from_secs(10))
            .unwrap();
    }

    // 6. Real spawned child exceeding stderr_bytes cap fails closed
    #[cfg(windows)]
    {
        let mut small_err_cfg = cfg;
        small_err_cfg.stderr_bytes = 64;
        let mut cmd = Command::new("powershell");
        cmd.args([
            "-NoProfile",
            "-Command",
            "[Console]::Error.WriteLine('X' * 512); Start-Sleep -Seconds 20",
        ]);
        let mut sup = ChildSupervisor::spawn(cmd, &small_err_cfg).unwrap();
        let res = sup.recv_message(Duration::from_secs(15));
        assert!(
            matches!(res, Err(EditorError::ProcessError(_))),
            "expected stderr cap ProcessError, got {res:?}"
        );
    }
    #[cfg(unix)]
    {
        let mut small_err_cfg = cfg;
        small_err_cfg.stderr_bytes = 64;
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            concat!(
                "s='XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX'\n",
                "printf '%s%s%s%s%s%s%s%s\\n' \"$s\" \"$s\" \"$s\" \"$s\" \"$s\" \"$s\" \"$s\" \"$s\" >&2\n",
                "sleep 20 & wait\n",
            ),
        ]);
        let start_t = Instant::now();
        let mut sup = ChildSupervisor::spawn(cmd, &small_err_cfg).unwrap();
        let res = sup.recv_message(Duration::from_secs(15));
        assert!(
            matches!(res, Err(EditorError::ProcessError(_))),
            "expected stderr cap ProcessError, got {res:?}"
        );
        drop(sup);
        let elapsed = start_t.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "stderr cap failure must terminate child and grandchild rapidly (took {elapsed:?})"
        );
    }
}
