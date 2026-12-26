//! Texts in the language of the player.
//!
//! What `text.get` gives is a live text: an ordinary string with the key and the values in it,
//! which becomes words where somebody reads it. So the same script runs on every computer with the
//! same results, and each player still sees their own language.

use std::collections::BTreeMap;

use mlua::Table;

use crate::api::{Library, fail, from_lua};
use crate::shared::Shared;
use crate::sight::need_screen;
use crate::value::ScriptValue;

/// A language that a game can be played in.
#[derive(Clone, Debug, PartialEq)]
pub struct LanguageInfo {
    /// Such as `de` or `pt-BR`.
    pub code: String,
    /// What those who speak it call it.
    pub name: String,
    /// Share of the texts that it has, from 0 to 1.
    pub done: f32,
}

/// The languages of a game. See [`crate::GameHost::words`].
pub trait WordHost {
    /// Makes finished words of a text for the player here.
    fn show(&mut self, text: &str) -> String;
    /// Whether a text with this key exists, in any language.
    fn has(&mut self, key: &str) -> bool;
    fn language(&self) -> String;
    /// Asked by whoever is about to show their names.
    fn languages(&mut self) -> Vec<LanguageInfo>;
    /// Shows everything in another language from now on, and remembers that. `None` goes by the
    /// language of the computer.
    fn set_language(&mut self, code: Option<&str>) -> Result<(), String>;
}

fn value(name: &str, value: ScriptValue, inside: bool) -> mlua::Result<words::Value> {
    Ok(match value {
        ScriptValue::Number(v) if !v.is_finite() => {
            return fail(format_args!("the value `{name}` must be a finite number"));
        }
        ScriptValue::Number(v) => v.into(),
        ScriptValue::Bool(v) => v.into(),
        ScriptValue::Text(v) => words::Value::Text(v),
        ScriptValue::List(items) if !inside => {
            let items = items.into_iter().map(|item| self::value(name, item, true));
            words::Value::List(items.collect::<mlua::Result<_>>()?)
        }
        // An empty table is an empty list.
        ScriptValue::Map(map) if map.is_empty() && !inside => words::Value::List(Vec::new()),
        _ => {
            return fail(format_args!(
                "the value `{name}` must be a number, a text, true, false or a list of those"
            ));
        }
    })
}

fn values(
    lua: &mlua::Lua,
    s: &Shared,
    given: Option<Table>,
) -> mlua::Result<BTreeMap<String, words::Value>> {
    let Some(given) = given else {
        return Ok(BTreeMap::new());
    };
    match from_lua(lua, s, &mlua::Value::Table(given))? {
        ScriptValue::Map(map) => map
            .into_iter()
            .map(|(name, v)| {
                let v = value(&name, v, false)?;
                Ok((name, v))
            })
            .collect(),
        _ => fail("the values need names, such as { count = 3 }"),
    }
}

/// Finished words, for the log.
pub(crate) fn finished(s: &Shared, text: String) -> mlua::Result<String> {
    if !words::is_live(&text) {
        return Ok(text);
    }
    s.host(|host| host.words().map(|words| words.show(&text)))
        .map(|shown| shown.unwrap_or(text))
}

pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("get", |lua, s, (key, given): (String, Option<Table>)| {
        words::check_key(&key).map_err(mlua::Error::runtime)?;
        Ok(words::live(&key, &values(lua, s, given)?))
    })?;
    lib.add(
        "format",
        |lua, s, (message, given): (String, Option<Table>)| {
            let given = values(lua, s, given)?;
            words::live_message(&message, &given).map_err(mlua::Error::runtime)
        },
    )?;
    lib.add("has", |_, s, key: String| {
        s.host(|host| host.words().is_some_and(|words| words.has(&key)))
    })?;
    lib.add("plain", |_, s, text: String| {
        need_screen(s, "text.plain")?;
        finished(s, text)
    })?;
    lib.add("language", |_, s, ()| {
        need_screen(s, "text.language")?;
        s.host(|host| host.words().map(|words| words.language()))
    })?;
    lib.add("languages", |lua, s, ()| {
        let known = s.host(|host| host.words().map(|words| words.languages()))?;
        let known = known.unwrap_or_default().into_iter().map(|language| {
            let out = lua.create_table()?;
            out.raw_set("code", language.code)?;
            out.raw_set("name", language.name)?;
            out.raw_set("done", language.done)?;
            Ok(out)
        });
        lua.create_sequence_from(known.collect::<mlua::Result<Vec<_>>>()?)
    })?;
    lib.add("set_language", |_, s, code: Option<String>| {
        need_screen(s, "text.set_language")?;
        s.host(|host| match host.words() {
            Some(words) => words.set_language(code.as_deref()),
            None => Err("this game has no languages".to_owned()),
        })?
        .map_err(mlua::Error::runtime)
    })
}
