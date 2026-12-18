//! Private translation only: never pass file JSON or reference targets to the
//! resolver. A world reference is a string, not a JSON Schema `$ref`.
use super::{PropertySchema, PropertyType, ValidationRule};
use anyhow::Result;
use jsonschema::{Keyword, PatternOptions, ValidationError, Validator, draft202012};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

// The graph stores name outside the property map. Nested names are ordinary fields.
fn required_in_properties(required: &[String]) -> impl Iterator<Item = &String> {
    required.iter().filter(|key| *key != "name")
}

impl super::ObjectTypeSchema {
    /// Required keys inside the JSON property map, excluding the separate node name.
    pub fn required_in_properties(&self) -> impl Iterator<Item = &String> {
        required_in_properties(&self.required_properties)
    }
}

pub(super) fn compile(
    fields: &HashMap<String, PropertySchema>,
    required: &[String],
) -> Result<Validator> {
    compile_fields(fields, required_in_properties(required))
}

pub(super) fn compile_fields<'a>(
    fields: &HashMap<String, PropertySchema>,
    required: impl Iterator<Item = &'a String>,
) -> Result<Validator> {
    let schema = object(fields, required);
    draft202012::options()
        .with_pattern_options(PatternOptions::regex())
        .with_keyword("minBytes", |_, n, _| {
            Ok(Box::new(Legacy::Min(n.as_u64().unwrap() as usize)))
        })
        .with_keyword("maxBytes", |_, n, _| {
            Ok(Box::new(Legacy::Max(n.as_u64().unwrap() as usize)))
        })
        .with_keyword("rustPattern", |_, value, _| {
            let regex = regex::Regex::new(value.as_str().unwrap())
                .map_err(|error| ValidationError::custom(error.to_string()))?;
            Ok(Box::new(Legacy::Pattern(regex)))
        })
        .build(&schema)
        .map_err(|error| anyhow::anyhow!("{}: {error}", error.instance_path()))
}

fn object<'a>(
    fields: &HashMap<String, PropertySchema>,
    required: impl Iterator<Item = &'a String>,
) -> Value {
    let mut required: Vec<_> = required.collect();
    required.sort();
    required.dedup();
    let properties: Map<_, _> = fields
        .iter()
        .map(|(key, field)| {
            (
                key.clone(),
                property(&field.property_type, field.validation.as_ref()),
            )
        })
        .collect();
    json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
}

fn property(kind: &PropertyType, rules: Option<&ValidationRule>) -> Value {
    let mut schema = match kind {
        PropertyType::String | PropertyType::Text | PropertyType::Reference(_) => {
            json!({"type":"string"})
        }
        PropertyType::Enum(values) => json!({"type":"string", "enum":values}),
        PropertyType::Boolean => json!({"type":"boolean"}),
        PropertyType::Number => json!({"type":"number"}),
        PropertyType::Array(item) => json!({"type":"array", "items":property(item, None)}),
        PropertyType::Object(fields) => object(
            fields,
            fields.iter().filter_map(|(key, field)| {
                field
                    .validation
                    .as_ref()
                    .is_some_and(|rule| rule.required)
                    .then_some(key)
            }),
        ),
    };
    if let Some(rule) = rules {
        if let Some(min) = rule.min_length {
            schema["minBytes"] = json!(min);
        }
        if let Some(max) = rule.max_length {
            schema["maxBytes"] = json!(max);
        }
        if let Some(min) = rule.min_value {
            schema["minimum"] = json!(min);
        }
        if let Some(max) = rule.max_value {
            schema["maximum"] = json!(max);
        }
        if let Some(pattern) = &rule.pattern {
            // JSON Schema translates escapes such as \d to ECMA classes even
            // with the regex backend. Keep Rust Unicode semantics for these.
            let keyword = if pattern.contains('\\') {
                "rustPattern"
            } else {
                "pattern"
            };
            schema[keyword] = json!(pattern);
        }
        if let Some(values) = &rule.allowed_values {
            if let PropertyType::Enum(variants) = kind {
                if variants != values {
                    schema["allOf"] = json!([{"enum":values}]);
                }
            } else {
                schema["enum"] = json!(values);
            }
        }
    }
    schema
}

// Remove these extensions only with an explicit world dialect migration:
// JSON Schema length counts code points, but persisted worlds count UTF-8 bytes.
enum Legacy {
    Min(usize),
    Max(usize),
    Pattern(regex::Regex),
}

impl<'i> Keyword<'i> for Legacy {
    fn is_valid(&self, instance: &'i Value) -> bool {
        let Some(text) = instance.as_str() else {
            return true;
        };
        match self {
            Self::Min(n) => text.len() >= *n,
            Self::Max(n) => text.len() <= *n,
            Self::Pattern(re) => re.is_match(text),
        }
    }

    fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        if self.is_valid(instance) {
            return Ok(());
        }
        Err(ValidationError::custom(match self {
            Self::Min(n) => format!("minimum length is {n}"),
            Self::Max(n) => format!("maximum length is {n}"),
            Self::Pattern(re) => format!("must match pattern {}", re.as_str()),
        }))
    }
}
