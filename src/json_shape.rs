//! Objects inside a request body that must be objects.
//!
//! serde reads a sequence as a struct, field by field in order, so
//! `"ticket": [null, null]` was a ticket with nothing on it and
//! `"acts": [["Aphex Twin"]]` an act. `server::JsonObject` refuses that for
//! the body itself (#114); these are for the objects within one. Use them as
//! `deserialize_with` on a field that holds a struct, with `serde(default)`
//! beside it when the field may be left out.

use serde::de::{value::MapAccessDeserializer, Deserialize, Deserializer, MapAccess, Visitor};
use std::{fmt, marker::PhantomData};

struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct OnlyAMap<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyAMap<T> {
            type Value = T;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map))
            }
        }
        d.deserialize_map(OnlyAMap(PhantomData)).map(Object)
    }
}

pub fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Object::deserialize(d).map(|o| o.0)
}

pub fn object_or_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<Object<T>>::deserialize(d).map(|o| o.map(|o| o.0))
}

pub fn objects<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Vec::<Object<T>>::deserialize(d).map(|v| v.into_iter().map(|o| o.0).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Default, PartialEq, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Part {
        a: Option<String>,
        b: Option<i64>,
    }

    #[derive(Debug, Deserialize)]
    struct Whole {
        #[serde(default, deserialize_with = "object")]
        one: Part,
        #[serde(default, deserialize_with = "object_or_null")]
        maybe: Option<Part>,
        #[serde(default, deserialize_with = "objects")]
        many: Vec<Part>,
    }

    #[test]
    fn a_list_is_not_an_object() {
        for bad in [
            r#"{"one": [null, null]}"#,
            r#"{"one": []}"#,
            r#"{"maybe": ["x", 1]}"#,
            r#"{"many": [["x"]]}"#,
            r#"{"many": [{"a": "x"}, []]}"#,
            r#"{"one": "x"}"#,
            r#"{"one": {"c": 1}}"#,
        ] {
            assert!(serde_json::from_str::<Whole>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn objects_null_and_absent_still_read() {
        let w: Whole =
            serde_json::from_str(r#"{"one": {"a": "x"}, "maybe": null, "many": [{}, {"b": 2}]}"#)
                .unwrap();
        assert_eq!(w.one.a.as_deref(), Some("x"));
        assert_eq!(w.maybe, None);
        assert_eq!(w.many, vec![Part::default(), Part { a: None, b: Some(2) }]);
        let empty: Whole = serde_json::from_str("{}").unwrap();
        assert_eq!((empty.one, empty.maybe, empty.many.len()), (Part::default(), None, 0));
    }
}
