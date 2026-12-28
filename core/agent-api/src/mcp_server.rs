//! A server for the Model Context Protocol on standard input and output, for programs that offer
//! a few tools. It opens no ports: whoever starts the program talks to it.

use std::io::{BufRead, Read, Write};

use foundation::json::{JsonValue, to_json_compact};

use crate::asset_gen::adapters::base64_encode;
use crate::mcp::{
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, json_obj,
    negotiate_mcp_version, parse_rpc_line, rpc_error, rpc_result,
};

/// Longest line that is read.
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// For calls before `initialize`.
pub const NOT_INITIALIZED: i64 = -32003;

/// A tool as a list of tools has it.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolInfo {
    pub name: &'static str,
    pub description: String,
    /// A JSON schema.
    pub input: JsonValue,
    /// It changes nothing.
    pub looks_only: bool,
}

/// What a tool answers with.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// A picture as a PNG file.
    Png(Vec<u8>),
}

/// The tools of a program.
pub trait Tools {
    fn name(&self) -> &'static str;
    fn version(&self) -> &'static str;
    /// What somebody has to know who has never seen these tools.
    fn instructions(&self) -> String;
    fn list(&self) -> Vec<ToolInfo>;
    /// Runs a tool of the list. The error is for whoever called it, to do it better.
    fn call(&mut self, name: &str, inputs: &JsonValue) -> Result<Vec<Part>, String>;
}

fn text(text: impl Into<String>) -> JsonValue {
    JsonValue::String(text.into())
}

/// Something wrong with the call itself: its number and what it is.
type Wrong = (i64, String);

/// One conversation.
pub struct Server<T> {
    pub tools: T,
    greeted: bool,
}

impl<T: Tools> Server<T> {
    pub fn new(tools: T) -> Self {
        Self {
            tools,
            greeted: false,
        }
    }

    /// Answers until the input ends.
    pub fn serve(
        &mut self,
        mut input: impl BufRead,
        mut output: impl Write,
    ) -> std::io::Result<()> {
        loop {
            let mut raw = Vec::new();
            let most = MAX_LINE_BYTES as u64 + 1;
            if (&mut input).take(most).read_until(b'\n', &mut raw)? == 0 {
                return Ok(());
            }
            let reply = if raw.len() > MAX_LINE_BYTES && !raw.ends_with(b"\n") {
                // The rest of it, without keeping it.
                while !raw.ends_with(b"\n") && !raw.is_empty() {
                    raw.clear();
                    (&mut input).take(most).read_until(b'\n', &mut raw)?;
                }
                let problem = "the line is too long";
                Some(rpc_error(JsonValue::Null, INVALID_REQUEST, problem, None))
            } else {
                match std::str::from_utf8(&raw) {
                    Ok(line) if line.trim().is_empty() => None,
                    Ok(line) => self.answer(line.trim()),
                    Err(_) => {
                        let problem = "the line is not UTF-8";
                        Some(rpc_error(JsonValue::Null, PARSE_ERROR, problem, None))
                    }
                }
            };
            if let Some(reply) = reply {
                output.write_all(reply.as_bytes())?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
    }

    /// The answer to one line, or nothing if it wants none.
    pub fn answer(&mut self, line: &str) -> Option<String> {
        let request = match parse_rpc_line(line) {
            Ok(request) => request,
            Err(problem) => return Some(rpc_error(JsonValue::Null, PARSE_ERROR, &problem, None)),
        };
        let id = request.get("id").cloned();
        let is_two = request.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0");
        let method = request.get("method").and_then(JsonValue::as_str);
        let (true, Some(method)) = (is_two, method) else {
            let id = id.unwrap_or(JsonValue::Null);
            let problem = "it should say jsonrpc 2.0 and name a method";
            return Some(rpc_error(id, INVALID_REQUEST, problem, None));
        };
        let nothing = json_obj(Vec::new());
        let inputs = request.get("params").unwrap_or(&nothing);
        let done = self.run(method, inputs);
        let id = id?;
        Some(match done {
            Ok(result) => rpc_result(id, result),
            Err((code, problem)) => rpc_error(id, code, &problem, None),
        })
    }

    fn run(&mut self, method: &str, inputs: &JsonValue) -> Result<JsonValue, Wrong> {
        match method {
            "initialize" => {
                self.greeted = true;
                let version = inputs.get("protocolVersion").and_then(JsonValue::as_str);
                let about = json_obj(vec![
                    ("name", text(self.tools.name())),
                    ("version", text(self.tools.version())),
                ]);
                let same = json_obj(vec![("listChanged", JsonValue::Bool(false))]);
                Ok(json_obj(vec![
                    ("protocolVersion", text(negotiate_mcp_version(version))),
                    ("capabilities", json_obj(vec![("tools", same)])),
                    ("serverInfo", about),
                    ("instructions", text(self.tools.instructions())),
                ]))
            }
            "ping" | "notifications/initialized" => Ok(json_obj(Vec::new())),
            _ if !self.greeted => Err((NOT_INITIALIZED, "call initialize first".to_owned())),
            "tools/list" => {
                let all = self.tools.list().into_iter().map(|tool| {
                    let hints = json_obj(vec![
                        ("readOnlyHint", JsonValue::Bool(tool.looks_only)),
                        ("openWorldHint", JsonValue::Bool(false)),
                    ]);
                    json_obj(vec![
                        ("name", text(tool.name)),
                        ("description", text(tool.description)),
                        ("inputSchema", tool.input),
                        ("annotations", hints),
                    ])
                });
                Ok(json_obj(vec![("tools", JsonValue::Array(all.collect()))]))
            }
            "tools/call" => {
                let name = inputs.get("name").and_then(JsonValue::as_str);
                let known = self.tools.list();
                let name = name.filter(|name| known.iter().any(|tool| tool.name == *name));
                let name = name.ok_or((INVALID_PARAMS, "there is no such tool".to_owned()))?;
                let nothing = json_obj(Vec::new());
                let given = inputs.get("arguments").unwrap_or(&nothing);
                let (parts, failed) = match self.tools.call(name, given) {
                    Ok(parts) => (parts, false),
                    Err(problem) => (vec![Part::Text(problem)], true),
                };
                let content = parts.into_iter().map(|part| match part {
                    Part::Text(words) => {
                        json_obj(vec![("type", text("text")), ("text", text(words))])
                    }
                    Part::Png(bytes) => json_obj(vec![
                        ("type", text("image")),
                        ("data", text(base64_encode(&bytes))),
                        ("mimeType", text("image/png")),
                    ]),
                });
                Ok(json_obj(vec![
                    ("content", JsonValue::Array(content.collect())),
                    ("isError", JsonValue::Bool(failed)),
                ]))
            }
            _ => Err((METHOD_NOT_FOUND, format!("there is no method `{method}`"))),
        }
    }
}

/// One line of JSON, for a [`Part::Text`].
pub fn line(value: &JsonValue) -> String {
    to_json_compact(value).unwrap_or_else(|_| "null".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;

    impl Tools for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }

        fn version(&self) -> &'static str {
            "1"
        }

        fn instructions(&self) -> String {
            "Say something.".to_owned()
        }

        fn list(&self) -> Vec<ToolInfo> {
            vec![ToolInfo {
                name: "say",
                description: "Says it.".to_owned(),
                input: json_obj(vec![("type", text("object"))]),
                looks_only: true,
            }]
        }

        fn call(&mut self, _: &str, inputs: &JsonValue) -> Result<Vec<Part>, String> {
            match inputs.get("words").and_then(JsonValue::as_str) {
                Some(words) => Ok(vec![Part::Text(words.to_owned()), Part::Png(vec![1, 2, 3])]),
                None => Err("no words".to_owned()),
            }
        }
    }

    #[test]
    fn a_conversation_over_lines() {
        let long = format!("{{\"x\":\"{}\"}}", "y".repeat(3 * MAX_LINE_BYTES));
        let lines = [
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "",
            "nonsense",
            &long,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"say","arguments":{"words":"hello"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"say"}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"shout"}}"#,
        ];
        let mut out = Vec::new();
        Server::new(Echo)
            .serve(lines.join("\n").as_bytes(), &mut out)
            .unwrap();
        let out = String::from_utf8(out).unwrap();
        let answers: Vec<&str> = out.lines().collect();
        assert_eq!(answers.len(), 7, "{out}");
        assert!(answers[0].contains("call initialize first"));
        assert!(answers[1].contains(r#""protocolVersion":"2025-06-18""#));
        assert!(answers[2].contains("-32700") && answers[3].contains("too long"));
        assert!(
            answers[4].contains(r#""text":"hello""#) && answers[4].contains(r#""data":"AQID""#)
        );
        assert!(answers[5].contains(r#""isError":true"#) && answers[5].contains("no words"));
        assert!(answers[6].contains("there is no such tool"));
    }
}
