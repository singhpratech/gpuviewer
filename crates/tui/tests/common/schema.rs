//! A small JSON Schema (draft 2020-12) validator covering exactly the keywords
//! `docs/spec/ndjson-v1.schema.json` uses — the schema's automated consumer.
//!
//! Before this, the schema had no consumer at all: the conformance suite hand-asserted
//! the wire format, so the schema could drift from the stream silently. A full validator
//! crate (`jsonschema`) would pull an HTTP client and dozens of crates into the dev
//! graph; this one is ~120 lines and REFUSES any keyword it does not implement, so a
//! schema edit that relies on unsupported semantics fails loudly instead of passing
//! vacuously.

use serde_json::Value;

/// Keywords this validator implements (plus pure annotations it may ignore).
const SUPPORTED: &[&str] = &[
    "$schema",
    "$id",
    "$defs",
    "$ref",
    "title",
    "description",
    "type",
    "const",
    "enum",
    "required",
    "properties",
    "items",
    "oneOf",
    "minimum",
    "maximum",
];

pub struct Schema {
    root: Value,
}

impl Schema {
    pub fn load() -> Self {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/spec/ndjson-v1.schema.json"
        );
        let text = std::fs::read_to_string(path).expect("read ndjson-v1.schema.json");
        let root: Value = serde_json::from_str(&text).expect("schema is JSON");
        check_keywords(&root, "#");
        Self { root }
    }

    /// Validate one instance against the root schema; `Err` lists every violation.
    pub fn validate(&self, v: &Value) -> Result<(), Vec<String>> {
        let mut errs = Vec::new();
        self.check(&self.root, v, "$", &mut errs);
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs)
        }
    }

    fn resolve<'a>(&'a self, r: &str) -> &'a Value {
        let name = r
            .strip_prefix("#/$defs/")
            .unwrap_or_else(|| panic!("unsupported $ref {r}"));
        let s = &self.root["$defs"][name];
        assert!(!s.is_null(), "dangling $ref {r}");
        s
    }

    fn check(&self, s: &Value, v: &Value, at: &str, errs: &mut Vec<String>) {
        let Some(obj) = s.as_object() else { return };
        if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
            self.check(self.resolve(r), v, at, errs);
        }
        if let Some(t) = obj.get("type") {
            let ok = match t {
                Value::String(t) => type_ok(t, v),
                Value::Array(ts) => ts.iter().filter_map(Value::as_str).any(|t| type_ok(t, v)),
                _ => false,
            };
            if !ok {
                errs.push(format!("{at}: expected type {t}, got {v}"));
                return;
            }
        }
        if let Some(c) = obj.get("const") {
            if !json_eq(c, v) {
                errs.push(format!("{at}: expected const {c}, got {v}"));
            }
        }
        if let Some(Value::Array(e)) = obj.get("enum") {
            if !e.iter().any(|x| json_eq(x, v)) {
                errs.push(format!("{at}: {v} not in enum {e:?}"));
            }
        }
        if let Some(n) = v.as_f64() {
            if let Some(min) = obj.get("minimum").and_then(Value::as_f64) {
                if n < min {
                    errs.push(format!("{at}: {n} < minimum {min}"));
                }
            }
            if let Some(max) = obj.get("maximum").and_then(Value::as_f64) {
                if n > max {
                    errs.push(format!("{at}: {n} > maximum {max}"));
                }
            }
        }
        if let Some(o) = v.as_object() {
            if let Some(Value::Array(req)) = obj.get("required") {
                for k in req.iter().filter_map(Value::as_str) {
                    if !o.contains_key(k) {
                        errs.push(format!("{at}: missing required key `{k}`"));
                    }
                }
            }
            if let Some(Value::Object(props)) = obj.get("properties") {
                for (k, ps) in props {
                    if let Some(x) = o.get(k) {
                        self.check(ps, x, &format!("{at}.{k}"), errs);
                    }
                }
            }
        }
        if let (Some(items), Some(arr)) = (obj.get("items"), v.as_array()) {
            for (i, x) in arr.iter().enumerate() {
                self.check(items, x, &format!("{at}[{i}]"), errs);
            }
        }
        if let Some(Value::Array(alts)) = obj.get("oneOf") {
            let mut matched = 0;
            let mut why = Vec::new();
            for a in alts {
                let mut e = Vec::new();
                self.check(a, v, at, &mut e);
                if e.is_empty() {
                    matched += 1;
                } else {
                    why.push(e.join("; "));
                }
            }
            if matched != 1 {
                errs.push(format!(
                    "{at}: oneOf matched {matched} alternatives (want exactly 1): {why:?}"
                ));
            }
        }
    }
}

fn type_ok(t: &str, v: &Value) -> bool {
    match t {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "number" => v.is_number(),
        // 2020-12: an integer is any number with a zero fractional part.
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        other => panic!("unsupported type keyword value {other}"),
    }
}

/// Numeric equality across integer/float representations (`1` == `1.0`), structural
/// otherwise.
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) if a.is_number() && b.is_number() => x == y,
        _ => a == b,
    }
}

/// Every schema keyword must be one this validator implements.
fn check_keywords(s: &Value, at: &str) {
    match s {
        Value::Object(o) => {
            for (k, v) in o {
                assert!(
                    SUPPORTED.contains(&k.as_str()),
                    "schema keyword `{k}` at {at} is not implemented by the test validator \
                     — implement it in tests/common/schema.rs before using it"
                );
                match k.as_str() {
                    "properties" | "$defs" => {
                        for (name, sub) in v.as_object().expect("map") {
                            check_keywords(sub, &format!("{at}/{k}/{name}"));
                        }
                    }
                    "items" => check_keywords(v, &format!("{at}/items")),
                    "oneOf" => {
                        for (i, sub) in v.as_array().expect("array").iter().enumerate() {
                            check_keywords(sub, &format!("{at}/oneOf/{i}"));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => panic!("schema at {at} is not an object"),
    }
}
