//! Input checks. The errors have the same format as in the Python versions
//! (Pydantic), because clients may read them.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::models::auto_slug;

#[derive(Clone, Debug, Serialize)]
pub struct FieldError {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub loc: Vec<Value>,
    pub msg: String,
    pub input: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx: Option<Value>,
}

/// One readable line for the API and the web UI.
pub fn message(errors: &[FieldError]) -> String {
    let lines: Vec<_> = errors
        .iter()
        .map(|e| {
            format!(
                "{}: {}",
                e.loc.last().and_then(Value::as_str).unwrap_or("body"),
                e.msg
            )
        })
        .collect();
    lines.join("; ")
}

pub struct Checker {
    place: &'static str,
    pub errors: Vec<FieldError>,
}

impl Checker {
    pub fn new(place: &'static str) -> Self {
        Self {
            place,
            errors: Vec::new(),
        }
    }

    pub fn fail<T>(
        &mut self,
        name: &str,
        input: &Value,
        kind: &'static str,
        msg: impl Into<String>,
        ctx: Option<Value>,
    ) -> Option<T> {
        self.errors.push(FieldError {
            kind,
            loc: vec![self.place.into(), name.into()],
            msg: msg.into(),
            input: input.clone(),
            ctx,
        });
        None
    }

    fn text(&mut self, name: &str, input: &Value, min: usize, max: usize) -> Option<String> {
        let Some(text) = input.as_str() else {
            return self.fail(
                name,
                input,
                "string_type",
                "Input should be a valid string",
                None,
            );
        };
        let length = text.chars().count();
        if length < min {
            let msg = format!("String should have at least {min} character");
            return self.fail(
                name,
                input,
                "string_too_short",
                msg,
                Some(json!({"min_length": min})),
            );
        }
        if length > max {
            let msg = format!("String should have at most {max} characters");
            return self.fail(
                name,
                input,
                "string_too_long",
                msg,
                Some(json!({"max_length": max})),
            );
        }
        Some(text.to_owned())
    }

    pub fn int(&mut self, name: &str, input: &Value, min: i64, max: i64) -> Option<i64> {
        let number = match input {
            Value::Number(n) => match n.as_i64().or_else(|| whole(n.as_f64()?)) {
                Some(number) => number,
                None => {
                    let msg =
                        "Input should be a valid integer, got a number with a fractional part";
                    return self.fail(name, input, "int_from_float", msg, None);
                }
            },
            Value::String(text) => {
                let text = text.trim();
                match text.parse().ok().or_else(|| whole(text.parse().ok()?)) {
                    Some(number) => number,
                    None => {
                        let msg =
                            "Input should be a valid integer, unable to parse string as an integer";
                        return self.fail(name, input, "int_parsing", msg, None);
                    }
                }
            }
            _ => {
                return self.fail(
                    name,
                    input,
                    "int_type",
                    "Input should be a valid integer",
                    None,
                );
            }
        };
        if number < min {
            return self.too_small(name, input, json!(min));
        }
        if number > max {
            return self.too_large(name, input, json!(max));
        }
        Some(number)
    }

    pub fn float(&mut self, name: &str, input: &Value, range: Option<(f64, f64)>) -> Option<f64> {
        let number = match input {
            Value::Number(n) => n.as_f64(),
            Value::String(text) => match text.trim().parse::<f64>() {
                Ok(number) => Some(number),
                Err(_) => {
                    let msg = "Input should be a valid number, unable to parse string as a number";
                    return self.fail(name, input, "float_parsing", msg, None);
                }
            },
            _ => {
                return self.fail(
                    name,
                    input,
                    "float_type",
                    "Input should be a valid number",
                    None,
                );
            }
        };
        let Some(number) = number.filter(|n| n.is_finite()) else {
            return self.fail(
                name,
                input,
                "finite_number",
                "Input should be a finite number",
                None,
            );
        };
        if let Some((min, max)) = range {
            if number < min {
                return self.too_small(name, input, json!(min));
            }
            if number > max {
                return self.too_large(name, input, json!(max));
            }
        }
        Some(number)
    }

    pub fn bool(&mut self, name: &str, input: &Value) -> Option<bool> {
        let word = match input {
            Value::Bool(value) => return Some(*value),
            Value::Number(number) => number.to_string(),
            Value::String(text) => text.to_lowercase(),
            _ => {
                return self.fail(
                    name,
                    input,
                    "bool_type",
                    "Input should be a valid boolean",
                    None,
                );
            }
        };
        match word.as_str() {
            "1" | "true" | "t" | "yes" | "y" | "on" => Some(true),
            "0" | "false" | "f" | "no" | "n" | "off" => Some(false),
            _ => {
                let msg = "Input should be a valid boolean, unable to interpret input";
                self.fail(name, input, "bool_parsing", msg, None)
            }
        }
    }

    fn too_small<T>(&mut self, name: &str, input: &Value, min: Value) -> Option<T> {
        let msg = format!("Input should be greater than or equal to {}", plain(&min));
        self.fail(
            name,
            input,
            "greater_than_equal",
            msg,
            Some(json!({"ge": min})),
        )
    }

    fn too_large<T>(&mut self, name: &str, input: &Value, max: Value) -> Option<T> {
        let msg = format!("Input should be less than or equal to {}", plain(&max));
        self.fail(
            name,
            input,
            "less_than_equal",
            msg,
            Some(json!({"le": max})),
        )
    }
}

fn whole(number: f64) -> Option<i64> {
    (number.fract() == 0.0 && number.abs() < 1e15).then_some(number as i64)
}

/// 300.0 is shown as 300.
fn plain(number: &Value) -> String {
    number.as_f64().unwrap_or_default().to_string()
}

/// Check the fields a user can set and convert them to their real types.
///
/// A new or stored configuration needs all required fields. An update has only
/// some fields, and null is checked later together with the stored values.
pub fn config_fields(
    input: &Map<String, Value>,
    update: bool,
) -> Result<Map<String, Value>, Vec<FieldError>> {
    let mut check = Checker::new("body");
    let mut fields = Map::new();
    for name in [
        "name",
        "slug",
        "sip_user",
        "sip_server",
        "sip_port",
        "caller_name",
        "caller_user",
        "ring_duration",
        "overlap_behavior",
        "local_port",
        "enabled",
    ] {
        let Some(value) = input.get(name) else {
            let default = match name {
                _ if update => continue,
                "slug" => Value::Null,
                "sip_port" => json!(5060),
                "caller_user" => json!("107"),
                "ring_duration" => json!(30.0),
                "overlap_behavior" => json!("ignore"),
                "local_port" => json!(5062),
                "enabled" => json!(true),
                _ => {
                    let whole = Value::Object(input.clone());
                    check.fail::<()>(name, &whole, "missing", "Field required", None);
                    continue;
                }
            };
            fields.insert(name.into(), default);
            continue;
        };
        if value.is_null() && (update || name == "slug") {
            let slug = match fields.get("name").and_then(Value::as_str) {
                Some(name) if !update => json!(auto_slug(name)),
                _ => Value::Null,
            };
            fields.insert(name.into(), slug);
            continue;
        }
        let checked = match name {
            "slug" => check.text(name, value, 0, 50).map(Value::from),
            "sip_server" => check.text(name, value, 1, 255).and_then(|server| {
                if !update && server.starts_with("http") {
                    let msg = "Value error, Server must be hostname or IP, not URL";
                    return check.fail(name, value, "value_error", msg, Some(json!({"error": {}})));
                }
                Some(server.into())
            }),
            "caller_user" => check.text(name, value, 0, 100).map(Value::from),
            "sip_port" => check.int(name, value, 1, 65535).map(Value::from),
            "local_port" => check.int(name, value, 1024, 65535).map(Value::from),
            "ring_duration" => check
                .float(name, value, Some((0.1, 300.0)))
                .map(Value::from),
            "enabled" => check.bool(name, value).map(Value::from),
            "overlap_behavior" => match value.as_str() {
                Some("ignore" | "extend" | "replace") => Some(value.clone()),
                _ => {
                    let expected = "'ignore', 'extend' or 'replace'";
                    let msg = format!("Input should be {expected}");
                    check.fail(
                        name,
                        value,
                        "enum",
                        msg,
                        Some(json!({"expected": expected})),
                    )
                }
            },
            _ => check.text(name, value, 1, 100).map(Value::from),
        };
        if let Some(checked) = checked {
            fields.insert(name.into(), checked);
        }
    }
    if check.errors.is_empty() {
        Ok(fields)
    } else {
        Err(check.errors)
    }
}
