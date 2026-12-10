//! The process-skipping NDJSON parse behind [`super::parse_line`].

use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;
use std::marker::PhantomData;

/// Which keys of an object are kept, and what a non-object reads as.
pub trait Shape {
    /// `Some(true)`: keep as a full `Value`; `Some(false)`: the nested device list;
    /// `None`: skip without materializing.
    fn keep(key: &str) -> Option<bool>;
    /// A non-object reads as `null` (a device) instead of a parse error (the top
    /// level: a JSON line that is not an object is not NDJSON v1).
    const NON_OBJECT_IS_NULL: bool;
}

/// A line's top level: the frame/event keys the fold reads.
pub struct Top;
impl Shape for Top {
    fn keep(key: &str) -> Option<bool> {
        match key {
            "devices" => Some(false),
            "v" | "type" | "ts_ms" | "kind" | "device" | "severity" | "title" => Some(true),
            _ => None,
        }
    }
    const NON_OBJECT_IS_NULL: bool = false;
}

/// One `devices[]` element: identity, total memory, and the (small) sample — never
/// `processes` (large), `info`, or anything else.
pub struct Device;
impl Shape for Device {
    fn keep(key: &str) -> Option<bool> {
        matches!(key, "id" | "name" | "mem_total_bytes" | "sample").then_some(true)
    }
    const NON_OBJECT_IS_NULL: bool = true;
}

pub struct Loose<S>(pub Value, PhantomData<S>);

impl<'de, S: Shape> Deserialize<'de> for Loose<S> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ObjectVisitor::<S>(PhantomData))
            .map(|v| Loose(v, PhantomData))
    }
}

struct ObjectVisitor<S>(PhantomData<S>);

impl<S: Shape> ObjectVisitor<S> {
    fn non_object<E: serde::de::Error>() -> Result<Value, E> {
        if S::NON_OBJECT_IS_NULL {
            Ok(Value::Null)
        } else {
            Err(E::custom("not an object"))
        }
    }
}

impl<'de, S: Shape> Visitor<'de> for ObjectVisitor<S> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON object")
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Value, E> {
        Self::non_object()
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Value, E> {
        Self::non_object()
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Value, E> {
        Self::non_object()
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Value, E> {
        Self::non_object()
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Value, E> {
        Self::non_object()
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
        Self::non_object()
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Self::non_object()
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            match S::keep(&key) {
                Some(true) => {
                    let v = map.next_value::<Value>()?;
                    out.insert(key, v);
                }
                Some(false) => {
                    let v = map.next_value::<Devices>()?;
                    out.insert(key, v.0);
                }
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Value::Object(out))
    }
}

/// The `devices` value: an array of [`Device`]s, anything else `null`.
struct Devices(Value);

impl<'de> Deserialize<'de> for Devices {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(DevicesVisitor).map(Devices)
    }
}

struct DevicesVisitor;

impl<'de> Visitor<'de> for DevicesVisitor {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a device list")
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(d) = seq.next_element::<Loose<Device>>()? {
            out.push(d.0);
        }
        Ok(Value::Array(out))
    }
}
