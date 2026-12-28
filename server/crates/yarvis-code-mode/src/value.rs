//! JSON to the program's values and back.

use monty_types::{MontyObject, ObjectRef};
use serde_json::{Map, Number, Value};

use crate::MAX_OUTPUT_BYTES;

pub(crate) fn from_json(value: &Value) -> Result<MontyObject, String> {
    Ok(match value {
        Value::Null => MontyObject::none(),
        Value::Bool(b) => MontyObject::bool(*b),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(int), _) => MontyObject::int(int),
            // As a float, a larger whole number would silently change.
            (None, Some(float)) if n.is_f64() => MontyObject::float(float),
            _ => return Err(format!("the number {n} is too large for a program")),
        },
        Value::String(s) => MontyObject::string(s.as_str()),
        Value::Array(items) => {
            MontyObject::list(items.iter().map(from_json).collect::<Result<Vec<_>, _>>()?)
        }
        Value::Object(map) => MontyObject::dict(
            map.iter()
                .map(|(key, v)| Ok((MontyObject::string(key.as_str()), from_json(v)?)))
                .collect::<Result<Vec<_>, String>>()?,
        ),
    })
}

/// Nesting in a value a program sends back. Converting one, writing it out and
/// dropping it each recurse, so a deep enough one would overflow the stack.
const MAX_DEPTH: usize = 100;

/// The value as JSON, or why it can't be. A tuple becomes a list.
pub(crate) fn to_json(value: ObjectRef<'_>) -> Result<Value, String> {
    let mut room = MAX_OUTPUT_BYTES;
    let json = convert(value, 0, &mut room)?;
    // `convert` only estimates the size, so the exact one is checked here.
    if json.to_string().len() > MAX_OUTPUT_BYTES {
        return Err(too_big());
    }
    Ok(json)
}

fn too_big() -> String {
    format!("it is over {MAX_OUTPUT_BYTES} bytes, so keep only what you need")
}

/// Stops once `room` bytes are spent. A program can hold the same list in many
/// places at no cost to itself, and JSON writes it out each time, so a few
/// lines could otherwise use up the server's memory.
fn convert(value: ObjectRef<'_>, depth: usize, room: &mut usize) -> Result<Value, String> {
    let spend = |room: &mut usize, bytes: usize| -> Result<(), String> {
        *room = room.checked_sub(bytes).ok_or_else(too_big)?;
        Ok(())
    };
    spend(room, 1)?;
    if depth > MAX_DEPTH {
        return Err(format!("it is nested more than {MAX_DEPTH} deep"));
    }
    let kind = value.type_name();
    let unsupported = || format!("a {kind} can't be turned into JSON");
    match kind {
        "NoneType" => Ok(Value::Null),
        "bool" => value.as_bool().map(Value::Bool).ok_or_else(unsupported),
        "int" => value
            .as_int()
            .map(Value::from)
            .ok_or_else(|| "an int past 64 bits can't be turned into JSON".into()),
        "float" => value
            .as_float()
            .and_then(Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| "nan and inf can't be turned into JSON".into()),
        "str" => {
            let text = value.as_str().ok_or_else(unsupported)?;
            spend(room, text.len())?;
            Ok(text.into())
        }
        "list" | "tuple" => value
            .items()
            .ok_or_else(unsupported)?
            .into_iter()
            .map(|item| convert(item, depth + 1, room))
            .collect::<Result<_, _>>()
            .map(Value::Array),
        "dict" => {
            let mut map = Map::new();
            for (key, v) in value.pairs().ok_or_else(unsupported)? {
                let key = key
                    .as_str()
                    .ok_or("a dict needs string keys to be turned into JSON")?;
                spend(room, key.len())?;
                map.insert(key.to_string(), convert(v, depth + 1, room)?);
            }
            Ok(Value::Object(map))
        }
        _ => Err(unsupported()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn json_comes_back_as_it_went_in() {
        let value = json!({
            "none": null, "yes": true, "n": -3, "f": 1.5, "s": "é",
            "list": [1, [2], {"a": null}],
        });
        assert_eq!(to_json(from_json(&value).unwrap().as_ref()), Ok(value));
    }

    #[test]
    fn a_tuple_becomes_a_list() {
        let tuple = MontyObject::tuple([MontyObject::int(1), MontyObject::int(2)]);
        assert_eq!(to_json(tuple.as_ref()), Ok(json!([1, 2])));
    }

    #[test]
    fn refuses_a_value_too_big_or_too_deep() {
        let text = |n| MontyObject::string("a".repeat(n));
        assert!(to_json(text(MAX_OUTPUT_BYTES - 2).as_ref()).is_ok());
        assert!(to_json(text(MAX_OUTPUT_BYTES - 1).as_ref()).is_err());

        let mut deep = MontyObject::int(1);
        for _ in 0..=MAX_DEPTH {
            deep = MontyObject::list([deep]);
        }
        assert!(to_json(deep.as_ref()).unwrap_err().contains("nested"));
    }

    #[test]
    fn refuses_what_json_cant_hold() {
        for value in [
            MontyObject::set([MontyObject::int(1)]),
            MontyObject::bytes(*b"x"),
            MontyObject::float(f64::NAN),
            MontyObject::dict([(MontyObject::int(1), MontyObject::none())]),
        ] {
            assert!(to_json(value.as_ref()).is_err(), "{}", value.py_repr());
        }
        assert!(from_json(&json!(u64::MAX)).is_err());
    }
}
