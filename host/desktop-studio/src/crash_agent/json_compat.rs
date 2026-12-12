//! Zero-dependency `foundation::json::JsonValue` helpers for `desktop-studio::crash_agent`.

pub use foundation::json::{parse_json, to_json_compact, JsonValue};
pub type Value = JsonValue;
pub type Map<K, V> = std::collections::BTreeMap<K, V>;

pub fn set(obj: &mut JsonValue, key: &str, val: JsonValue) {
    if let JsonValue::Object(m) = obj {
        m.insert(key.to_owned(), val);
    } else {
        panic!("json_compat::set({key}): target is not a JsonValue::Object");
    }
}

pub fn json_string(val: &JsonValue) -> String {
    to_json_compact(val).unwrap_or_else(|_| "null".to_string())
}

pub trait IntoJson {
    fn into_json(self) -> JsonValue;
}

impl IntoJson for JsonValue {
    fn into_json(self) -> JsonValue {
        self
    }
}
impl IntoJson for bool {
    fn into_json(self) -> JsonValue {
        JsonValue::Bool(self)
    }
}
impl IntoJson for i32 {
    fn into_json(self) -> JsonValue {
        JsonValue::Int(i64::from(self))
    }
}
impl IntoJson for i64 {
    fn into_json(self) -> JsonValue {
        JsonValue::Int(self)
    }
}
impl IntoJson for u32 {
    fn into_json(self) -> JsonValue {
        JsonValue::Int(i64::from(self))
    }
}
impl IntoJson for usize {
    fn into_json(self) -> JsonValue {
        JsonValue::Int(self as i64)
    }
}
impl IntoJson for u64 {
    fn into_json(self) -> JsonValue {
        JsonValue::Int(self as i64)
    }
}
impl IntoJson for f64 {
    fn into_json(self) -> JsonValue {
        if self.is_finite() {
            JsonValue::Float(self)
        } else {
            JsonValue::Null
        }
    }
}
impl IntoJson for String {
    fn into_json(self) -> JsonValue {
        JsonValue::String(self)
    }
}
impl IntoJson for &String {
    fn into_json(self) -> JsonValue {
        JsonValue::String(self.clone())
    }
}
impl IntoJson for &str {
    fn into_json(self) -> JsonValue {
        JsonValue::String(self.to_owned())
    }
}
impl IntoJson for &&str {
    fn into_json(self) -> JsonValue {
        JsonValue::String((*self).to_owned())
    }
}
impl<T: IntoJson> IntoJson for Option<T> {
    fn into_json(self) -> JsonValue {
        match self {
            Some(v) => v.into_json(),
            None => JsonValue::Null,
        }
    }
}
impl<T: IntoJson> IntoJson for Vec<T> {
    fn into_json(self) -> JsonValue {
        JsonValue::Array(self.into_iter().map(IntoJson::into_json).collect())
    }
}

#[macro_export]
macro_rules! crash_json {
    (@obj $map:ident) => {};
    (@obj $map:ident $key:tt : { $($inner:tt)* } $(, $($rest:tt)*)?) => {{
        $map.insert(String::from($key), $crate::crash_json!({ $($inner)* }));
        $( $crate::crash_json!(@obj $map $($rest)*); )?
    }};
    (@obj $map:ident $key:tt : [ $($inner:tt)* ] $(, $($rest:tt)*)?) => {{
        $map.insert(String::from($key), $crate::crash_json!([ $($inner)* ]));
        $( $crate::crash_json!(@obj $map $($rest)*); )?
    }};
    (@obj $map:ident $key:tt : null $(, $($rest:tt)*)?) => {{
        $map.insert(String::from($key), foundation::json::JsonValue::Null);
        $( $crate::crash_json!(@obj $map $($rest)*); )?
    }};
    (@obj $map:ident $key:tt : true $(, $($rest:tt)*)?) => {{
        $map.insert(String::from($key), foundation::json::JsonValue::Bool(true));
        $( $crate::crash_json!(@obj $map $($rest)*); )?
    }};
    (@obj $map:ident $key:tt : false $(, $($rest:tt)*)?) => {{
        $map.insert(String::from($key), foundation::json::JsonValue::Bool(false));
        $( $crate::crash_json!(@obj $map $($rest)*); )?
    }};
    (@obj $map:ident $key:tt : $val:expr $(, $($rest:tt)*)?) => {{
        $map.insert(String::from($key), $crate::crash_agent::json_compat::IntoJson::into_json($val));
        $( $crate::crash_json!(@obj $map $($rest)*); )?
    }};
    (@arr $vec:ident) => {};
    (@arr $vec:ident { $($inner:tt)* } $(, $($rest:tt)*)?) => {{
        $vec.push($crate::crash_json!({ $($inner)* }));
        $( $crate::crash_json!(@arr $vec $($rest)*); )?
    }};
    (@arr $vec:ident [ $($inner:tt)* ] $(, $($rest:tt)*)?) => {{
        $vec.push($crate::crash_json!([ $($inner)* ]));
        $( $crate::crash_json!(@arr $vec $($rest)*); )?
    }};
    (@arr $vec:ident null $(, $($rest:tt)*)?) => {{
        $vec.push(foundation::json::JsonValue::Null);
        $( $crate::crash_json!(@arr $vec $($rest)*); )?
    }};
    (@arr $vec:ident true $(, $($rest:tt)*)?) => {{
        $vec.push(foundation::json::JsonValue::Bool(true));
        $( $crate::crash_json!(@arr $vec $($rest)*); )?
    }};
    (@arr $vec:ident false $(, $($rest:tt)*)?) => {{
        $vec.push(foundation::json::JsonValue::Bool(false));
        $( $crate::crash_json!(@arr $vec $($rest)*); )?
    }};
    (@arr $vec:ident $elem:expr $(, $($rest:tt)*)?) => {{
        $vec.push($crate::crash_agent::json_compat::IntoJson::into_json($elem));
        $( $crate::crash_json!(@arr $vec $($rest)*); )?
    }};
    (null) => {
        foundation::json::JsonValue::Null
    };
    (true) => {
        foundation::json::JsonValue::Bool(true)
    };
    (false) => {
        foundation::json::JsonValue::Bool(false)
    };
    ({}) => {{
        foundation::json::JsonValue::Object(std::collections::BTreeMap::new())
    }};
    ({ $($body:tt)* }) => {{
        let mut map = std::collections::BTreeMap::new();
        $crate::crash_json!(@obj map $($body)*);
        foundation::json::JsonValue::Object(map)
    }};
    ([]) => {{
        foundation::json::JsonValue::Array(Vec::new())
    }};
    ([ $($body:tt)* ]) => {{
        let mut items = Vec::new();
        $crate::crash_json!(@arr items $($body)*);
        foundation::json::JsonValue::Array(items)
    }};
    ($other:expr) => {
        $crate::crash_agent::json_compat::IntoJson::into_json($other)
    };
}

pub use crate::crash_json as json;
