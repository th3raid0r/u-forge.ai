//! Normalize by source, then adapt compiled failures to world diagnostics.
use super::{ObjectTypeSchema, PropertySchema, PropertyType, Selected};
use jsonschema::{Validator, error::ValidationErrorKind as Failure};
use serde::Deserialize;
use serde_json::{Map, Number, Value};
use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoercionPolicy {
    None,
    PrimitiveStrings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnknownPropertyPolicy {
    Error,
    Warning,
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NormalizationPolicy {
    pub coercion: CoercionPolicy,
    pub unknown_properties: UnknownPropertyPolicy,
}

impl NormalizationPolicy {
    pub(crate) const STRICT: Self = Self {
        coercion: CoercionPolicy::None,
        unknown_properties: UnknownPropertyPolicy::Error,
    };

    pub(crate) const PREFLIGHT: Self = Self {
        coercion: CoercionPolicy::PrimitiveStrings,
        unknown_properties: UnknownPropertyPolicy::Error,
    };

    pub(crate) const WARNING_ONLY_UNKNOWN: Self = Self {
        coercion: CoercionPolicy::None,
        unknown_properties: UnknownPropertyPolicy::Warning,
    };

    pub(crate) const IMPORT: Self = Self {
        coercion: CoercionPolicy::PrimitiveStrings,
        unknown_properties: UnknownPropertyPolicy::Drop,
    };
}

pub(crate) struct ObjectNormalization {
    pub normalized: Map<String, Value>,
    pub errors: Vec<PropertyIssue>,
    pub warnings: Vec<PropertyIssue>,
}

impl Selected<'_, ObjectTypeSchema> {
    pub(crate) fn normalize(
        &self,
        properties: &Map<String, Value>,
        policy: NormalizationPolicy,
    ) -> ObjectNormalization {
        normalize(self.definition, self.validator, properties, policy)
    }
}

fn normalize(
    schema: &ObjectTypeSchema,
    validator: &Validator,
    properties: &Map<String, Value>,
    policy: NormalizationPolicy,
) -> ObjectNormalization {
    let mut normalized = properties.clone();
    let mut warnings = Vec::new();
    if policy.coercion == CoercionPolicy::PrimitiveStrings {
        normalize_map(
            &schema.properties,
            &mut normalized,
            policy,
            "",
            &mut warnings,
        );
    }
    let instance = Value::Object(normalized);
    let mut errors = Vec::new();
    for issue in diagnostics(
        validator,
        &schema.properties,
        &schema.required_properties,
        &instance,
    ) {
        if matches!(issue, PropertyIssue::UnknownProperty { .. })
            && policy.unknown_properties == UnknownPropertyPolicy::Warning
        {
            warnings.push(issue);
        } else {
            errors.push(issue);
        }
    }
    let Value::Object(normalized) = instance else {
        unreachable!()
    };
    schema.check_anchor_keys(&normalized, &mut errors);
    ObjectNormalization {
        normalized,
        errors,
        warnings,
    }
}

// Failed conversions keep the source value for the validator to diagnose.
fn normalize_map(
    fields: &HashMap<String, PropertySchema>,
    map: &mut Map<String, Value>,
    policy: NormalizationPolicy,
    parent: &str,
    warnings: &mut Vec<PropertyIssue>,
) {
    map.retain(|key, value| {
        let path = join_path(parent, key);
        if let Some(field) = fields.get(key) {
            normalize_value(&field.property_type, value, policy, &path, warnings);
        } else if policy.unknown_properties == UnknownPropertyPolicy::Drop {
            warnings.push(PropertyIssue::UnknownProperty { key: path });
            return false;
        }
        true
    });
}

fn normalize_value(
    kind: &PropertyType,
    value: &mut Value,
    policy: NormalizationPolicy,
    path: &str,
    warnings: &mut Vec<PropertyIssue>,
) {
    match (kind, &mut *value) {
        (PropertyType::Object(fields), Value::Object(map)) => {
            normalize_map(fields, map, policy, path, warnings)
        }
        (PropertyType::Array(item), Value::Array(items)) => {
            for (index, value) in items.iter_mut().enumerate() {
                normalize_value(item, value, policy, &format!("{path}[{index}]"), warnings);
            }
        }
        (PropertyType::Number, Value::String(text)) => {
            if let Some(number) = text.parse().ok().and_then(Number::from_f64) {
                *value = Value::Number(number);
            }
        }
        (PropertyType::Boolean, Value::String(text)) => match text.to_lowercase().as_str() {
            "true" | "yes" | "1" => *value = Value::Bool(true),
            "false" | "no" | "0" => *value = Value::Bool(false),
            _ => {}
        },
        _ => {}
    }
}

// Preserve the old traversal order independently of keyword/hash iteration:
// required before other siblings, keys lexical, array indices numeric.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Segment {
    Missing(String),
    Key(String),
    Index(usize),
}

pub(super) fn diagnostics(
    validator: &Validator,
    fields: &HashMap<String, PropertySchema>,
    required: &[String],
    instance: &Value,
) -> Vec<PropertyIssue> {
    let mut issues = Vec::new();
    for error in validator.iter_errors(instance) {
        let mut path = Vec::new();
        let mut key = String::new();
        let mut kind: Option<&PropertyType> = None;
        let mut is_required = false;
        // Decode by parent type: numeric keys aren't necessarily array indices.
        for token in error.instance_path().as_str().split('/').skip(1) {
            let name = token.replace("~1", "/").replace("~0", "~");
            let field = match kind {
                Some(PropertyType::Array(item)) => {
                    path.push(Segment::Index(name.parse().expect("array index")));
                    key.push_str(&format!("[{name}]"));
                    kind = Some(item.as_ref());
                    is_required = false;
                    continue;
                }
                Some(PropertyType::Object(nested)) => &nested[&name],
                _ => &fields[&name],
            };
            is_required = if path.is_empty() {
                required.contains(&name)
            } else {
                field.validation.as_ref().is_some_and(|rule| rule.required)
            };
            kind = Some(&field.property_type);
            key = join_path(&key, &name);
            path.push(Segment::Key(name));
        }
        let value = error.instance().as_ref();
        let failed = |message| PropertyIssue::ValidationFailed {
            key: key.clone(),
            message,
        };
        let (rank, issue) = match error.kind() {
            Failure::AdditionalProperties { unexpected } => {
                for name in unexpected {
                    let mut order = path.clone();
                    order.push(Segment::Key(name.clone()));
                    issues.push((
                        order,
                        0,
                        PropertyIssue::UnknownProperty {
                            key: join_path(&key, name),
                        },
                    ));
                }
                continue;
            }
            Failure::Required { property } => {
                let name = property.as_str().unwrap();
                path.push(Segment::Missing(name.into()));
                (
                    0,
                    PropertyIssue::MissingRequired {
                        key: join_path(&key, name),
                    },
                )
            }
            Failure::Type { .. } if value.is_null() && is_required => {
                if let Some(Segment::Key(name)) = path.pop() {
                    path.push(Segment::Missing(name));
                }
                (0, PropertyIssue::MissingRequired { key })
            }
            Failure::Type { .. } => (
                0,
                PropertyIssue::TypeMismatch {
                    key,
                    expected: kind.expect("property type").name().into(),
                    actual: value_kind(value).into(),
                },
            ),
            Failure::Enum { options } => {
                let Some(text) = value.as_str() else {
                    continue;
                }; // reported by type
                let rank = if matches!(kind, Some(PropertyType::Enum(_)))
                    && !error.schema_path().as_str().contains("/allOf/0/enum")
                {
                    0
                } else {
                    4
                };
                (
                    rank,
                    PropertyIssue::InvalidEnum {
                        key,
                        value: text.into(),
                        allowed: Vec::deserialize(options.as_ref()).unwrap(),
                    },
                )
            }
            Failure::Minimum { limit } => (
                1,
                failed(format!("minimum value is {}", limit.as_f64().unwrap())),
            ),
            Failure::Maximum { limit } => (
                2,
                failed(format!("maximum value is {}", limit.as_f64().unwrap())),
            ),
            Failure::Pattern { pattern } => (3, failed(format!("must match pattern {pattern}"))),
            Failure::Custom { keyword, message } => (
                match keyword.as_str() {
                    "minBytes" => 1,
                    "maxBytes" => 2,
                    _ => 3,
                },
                failed(message.clone()),
            ),
            _ => (5, failed(error.to_string())),
        };
        issues.push((path, rank, issue));
    }
    issues.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    // A type-level enum failure takes precedence over any supplemental rules.
    issues.dedup_by(|next, prev| {
        next.0 == prev.0 && prev.1 == 0 && matches!(prev.2, PropertyIssue::InvalidEnum { .. })
    });
    issues.into_iter().map(|(_, _, issue)| issue).collect()
}

fn join_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_string()
    } else {
        format!("{parent}.{key}")
    }
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Describes one validation or coercion issue at a stable property path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PropertyIssue {
    /// Object type is absent from every authoritative cached schema.
    UnknownObjectType {
        object_type: String,
        valid: Vec<String>,
    },
    /// A required property is absent or explicitly null.
    MissingRequired { key: String },
    /// Value type does not match schema and could not be automatically coerced.
    TypeMismatch {
        key: String,
        expected: String,
        actual: String,
    },
    /// Property key is not declared in the schema for this object type.
    UnknownProperty { key: String },
    /// String value is not in the enum or allowed-values list.
    InvalidEnum {
        key: String,
        value: String,
        allowed: Vec<String>,
    },
    /// A length, numeric range, or regex constraint failed.
    ValidationFailed { key: String, message: String },
}

impl PropertyIssue {
    pub(crate) fn key(&self) -> &str {
        match self {
            Self::UnknownObjectType { .. } => "object_type",
            Self::MissingRequired { key }
            | Self::TypeMismatch { key, .. }
            | Self::UnknownProperty { key }
            | Self::InvalidEnum { key, .. }
            | Self::ValidationFailed { key, .. } => key,
        }
    }
}

impl fmt::Display for PropertyIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownObjectType { object_type, valid } => write!(
                f,
                "unknown object type '{object_type}' (valid types: {})",
                valid.join(", ")
            ),
            Self::MissingRequired { key } => {
                write!(f, "required property '{key}' is missing")
            }
            Self::TypeMismatch {
                key,
                expected,
                actual,
            } => write!(f, "property '{key}': expected {expected}, got {actual}"),
            Self::UnknownProperty { key } => {
                write!(f, "property '{key}' is not declared in schema")
            }
            Self::InvalidEnum {
                key,
                value,
                allowed,
            } => write!(
                f,
                "property '{key}': '{value}' is not an allowed value (allowed: {})",
                allowed.join(", ")
            ),
            Self::ValidationFailed { key, message } => {
                write!(f, "property '{key}': {message}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::ValidationRule;
    use serde_json::json;
    use std::collections::HashMap;

    fn normalize_object_properties(
        schema: &ObjectTypeSchema,
        properties: &Map<String, Value>,
        policy: NormalizationPolicy,
    ) -> ObjectNormalization {
        let validator =
            crate::schema::compiled::compile(&schema.properties, &schema.required_properties)
                .unwrap();
        normalize(schema, &validator, properties, policy)
    }

    fn comprehensive_schema() -> ObjectTypeSchema {
        let nested = HashMap::from([
            (
                "alias".to_string(),
                PropertySchema::string("alias").with_validation(ValidationRule::required()),
            ),
            ("count".to_string(), PropertySchema::number("count")),
        ]);
        ObjectTypeSchema::new("record".to_string(), "record".to_string())
            .with_property("title".to_string(), PropertySchema::string("title"))
            .with_property("notes".to_string(), PropertySchema::text("notes"))
            .with_property("rating".to_string(), PropertySchema::number("rating"))
            .with_property("active".to_string(), PropertySchema::boolean("active"))
            .with_property(
                "scores".to_string(),
                PropertySchema::array(PropertyType::Number),
            )
            .with_property(
                "profile".to_string(),
                PropertySchema::new(PropertyType::Object(nested), "profile".to_string()),
            )
            .with_property("owner".to_string(), PropertySchema::reference("npc"))
            .with_property(
                "state".to_string(),
                PropertySchema::new(
                    PropertyType::Enum(vec!["draft".to_string(), "final".to_string()]),
                    "state".to_string(),
                ),
            )
    }

    #[test]
    fn preflight_normalizes_every_property_type_recursively() {
        let schema = comprehensive_schema();
        let properties = json!({
            "title": "Record",
            "notes": "Long form",
            "rating": "3.5",
            "active": "YES",
            "scores": ["1", 2],
            "profile": { "alias": "R", "count": "4" },
            "owner": "npc-id",
            "state": "draft"
        })
        .as_object()
        .unwrap()
        .clone();

        let result =
            normalize_object_properties(&schema, &properties, NormalizationPolicy::PREFLIGHT);

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.normalized["rating"], json!(3.5));
        assert_eq!(result.normalized["active"], json!(true));
        assert_eq!(result.normalized["scores"], json!([1.0, 2]));
        assert_eq!(result.normalized["profile"]["count"], json!(4.0));
    }

    #[test]
    fn strict_policy_rejects_otherwise_coercible_values() {
        let schema = comprehensive_schema();
        let properties = json!({ "active": "yes", "rating": "3" })
            .as_object()
            .unwrap()
            .clone();

        let result = normalize_object_properties(&schema, &properties, NormalizationPolicy::STRICT);
        assert_eq!(
            result.errors,
            vec![
                PropertyIssue::TypeMismatch {
                    key: "active".to_string(),
                    expected: "boolean".to_string(),
                    actual: "string".to_string(),
                },
                PropertyIssue::TypeMismatch {
                    key: "rating".to_string(),
                    expected: "number".to_string(),
                    actual: "string".to_string(),
                },
            ]
        );
    }

    #[test]
    fn rules_and_multiple_issues_have_deterministic_order() {
        let schema = ObjectTypeSchema::new("record".to_string(), "record".to_string())
            .with_property(
                "summary".to_string(),
                PropertySchema::string("summary").with_validation(
                    ValidationRule::new()
                        .with_length_range(Some(3), Some(8))
                        .with_pattern("^[A-Z]".to_string())
                        .with_allowed_values(vec!["Alpha".to_string(), "Beta".to_string()]),
                ),
            )
            .with_property(
                "rating".to_string(),
                PropertySchema::number("rating")
                    .with_validation(ValidationRule::new().with_value_range(Some(1.0), Some(5.0))),
            );
        let properties = json!({ "summary": "x", "rating": 9 })
            .as_object()
            .unwrap()
            .clone();

        let first =
            normalize_object_properties(&schema, &properties, NormalizationPolicy::PREFLIGHT);
        let second =
            normalize_object_properties(&schema, &properties, NormalizationPolicy::PREFLIGHT);
        assert_eq!(first.errors, second.errors);
        assert_eq!(
            first
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec![
                "property 'rating': maximum value is 5",
                "property 'summary': minimum length is 3",
                "property 'summary': must match pattern ^[A-Z]",
                "property 'summary': 'x' is not an allowed value (allowed: Alpha, Beta)",
            ]
        );
    }

    #[test]
    fn absent_and_null_required_fields_report_once_in_sorted_order() {
        let schema = ObjectTypeSchema::new("record".to_string(), "record".to_string())
            .with_property("alpha".to_string(), PropertySchema::string("alpha"))
            .with_property("beta".to_string(), PropertySchema::string("beta"))
            .with_required_property("beta".to_string())
            .with_required_property("alpha".to_string());
        let properties = json!({ "beta": null }).as_object().unwrap().clone();

        let result =
            normalize_object_properties(&schema, &properties, NormalizationPolicy::PREFLIGHT);
        assert_eq!(
            result.errors,
            vec![
                PropertyIssue::MissingRequired {
                    key: "alpha".to_string(),
                },
                PropertyIssue::MissingRequired {
                    key: "beta".to_string(),
                },
            ]
        );
    }

    #[test]
    fn unknown_property_policy_selects_error_warning_or_drop() {
        let schema = ObjectTypeSchema::new("record".to_string(), "record".to_string());
        let properties = json!({ "unknown": 1 }).as_object().unwrap().clone();

        let strict = normalize_object_properties(&schema, &properties, NormalizationPolicy::STRICT);
        assert_eq!(strict.errors.len(), 1);
        assert!(strict.normalized.contains_key("unknown"));

        let warning = normalize_object_properties(
            &schema,
            &properties,
            NormalizationPolicy::WARNING_ONLY_UNKNOWN,
        );
        assert_eq!(warning.warnings.len(), 1);
        assert!(warning.normalized.contains_key("unknown"));

        let imported =
            normalize_object_properties(&schema, &properties, NormalizationPolicy::IMPORT);
        assert_eq!(imported.warnings.len(), 1);
        assert!(!imported.normalized.contains_key("unknown"));
    }

    #[test]
    fn byte_limits_rust_escapes_and_nested_diagnostic_paths_survive_compilation() {
        let nested = HashMap::from([
            (
                "0/~".into(),
                PropertySchema::string("code").with_validation(
                    ValidationRule::required()
                        .with_length_range(Some(2), Some(2))
                        .with_pattern(r"^\d$".into()),
                ),
            ),
            ("flag".into(), PropertySchema::boolean("flag")),
            (
                "color".into(),
                PropertySchema::new(PropertyType::Enum(vec!["blue".into()]), "color".into()),
            ),
        ]);
        let schema = ObjectTypeSchema::new("record".into(), String::new()).with_property(
            "rows".into(),
            PropertySchema::array(PropertyType::Object(nested)),
        );
        let input = json!({"rows":[
            {"0/~":"٣","flag":"YES","$ref":"file:///not-a-schema"},
            {"0/~":"3","color":false},
            {"0/~":"éé","color":"red"},
            {"0/~":null,"flag":null},
            {},
            null
        ]});
        let result = normalize_object_properties(
            &schema,
            input.as_object().unwrap(),
            NormalizationPolicy::IMPORT,
        );
        assert_eq!(result.normalized["rows"][0], json!({"0/~":"٣","flag":true}));
        assert_eq!(
            result.warnings,
            vec![PropertyIssue::UnknownProperty {
                key: "rows[0].$ref".into()
            }]
        );
        assert_eq!(
            result
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [
                "property 'rows[1].0/~': minimum length is 2",
                "property 'rows[1].color': expected enum, got boolean",
                "property 'rows[2].0/~': maximum length is 2",
                r"property 'rows[2].0/~': must match pattern ^\d$",
                "property 'rows[2].color': 'red' is not an allowed value (allowed: blue)",
                "required property 'rows[3].0/~' is missing",
                "property 'rows[3].flag': expected boolean, got null",
                "required property 'rows[4].0/~' is missing",
                "property 'rows[5]': expected object, got null",
            ]
        );
    }

    #[test]
    fn strict_patterns_preserve_rust_anchors_and_unicode_scripts() {
        let schema = ObjectTypeSchema::new("record".into(), String::new()).with_property(
            "code".into(),
            PropertySchema::string("code")
                .with_validation(ValidationRule::new().with_pattern(r"\A\p{Greek}+\z".into())),
        );
        for (text, valid) in [("Ω", true), ("aΩ", false), ("Ω\n", false)] {
            let result = normalize_object_properties(
                &schema,
                json!({"code":text}).as_object().unwrap(),
                NormalizationPolicy::STRICT,
            );
            assert_eq!(result.errors.is_empty(), valid, "{text:?}");
        }
    }

    #[test]
    fn failed_primitive_coercions_remain_type_errors() {
        let schema = ObjectTypeSchema::new("record".to_string(), "record".to_string())
            .with_property("active".to_string(), PropertySchema::boolean("active"))
            .with_property("rating".to_string(), PropertySchema::number("rating"));
        let properties = json!({ "active": "sometimes", "rating": "NaN" })
            .as_object()
            .unwrap()
            .clone();

        let result =
            normalize_object_properties(&schema, &properties, NormalizationPolicy::PREFLIGHT);
        assert_eq!(result.errors.len(), 2);
        assert!(
            result
                .errors
                .iter()
                .all(|issue| matches!(issue, PropertyIssue::TypeMismatch { .. }))
        );
    }
}
