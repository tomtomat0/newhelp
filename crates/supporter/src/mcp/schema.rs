//! The tools as the agent sees them ([`TOOLS`]) and the check of a call's
//! arguments against their input schema.

use serde_json::{Map, Value};
use std::sync::LazyLock;

/// The answer to `tools/list`: every tool with its description and schemas.
pub const TOOLS: &str = include_str!("tools.json");

static PARSED: LazyLock<Vec<Value>> = LazyLock::new(|| serde_json::from_str(TOOLS).expect("tools.json is valid"));

/// The input schema of the tool `name`, `None` if there is no such tool.
pub fn input(name: &str) -> Option<&'static Value> {
    PARSED.iter().find(|t| t["name"] == name).map(|t| &t["inputSchema"])
}

/// Checks `args` against an object schema of plain properties. The error says
/// what is wrong, for the agent to correct.
pub fn check(schema: &Value, args: &Map<String, Value>) -> Result<(), String> {
    let root = |s: String| Err(format!("validating \"arguments\": validating root: {s}"));
    let props = schema["properties"].as_object();
    let prop = |k: &String| props.and_then(|p| p.get(k));
    for (k, v) in args {
        if let Some(want) = prop(k).and_then(|p| p["type"].as_str()) {
            let has = type_of(v);
            if has != want && !(want == "number" && has == "integer") {
                let shown = v.as_str().map_or_else(|| v.to_string(), String::from);
                return root(format!("validating /properties/{k}: type: {shown} has type {has:?}, want {want:?}"));
            }
        }
    }
    let extra: Vec<_> = args.keys().filter(|k| prop(k).is_none()).collect();
    if !extra.is_empty() {
        return root(format!("unexpected additional properties {}", list(&extra)));
    }
    let required = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let missing: Vec<_> = required.filter(|k| !args.contains_key(*k)).collect();
    if !missing.is_empty() {
        return root(format!("required: missing properties: {}", list(&missing)));
    }
    Ok(())
}

fn list(names: &[impl std::fmt::Debug]) -> String {
    format!("[{}]", names.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(" "))
}

fn type_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() && n.as_f64().is_some_and(|f| f.fract() != 0.0) => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
