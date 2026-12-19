use super::AnchorCheck;
use super::validation::{NormalizationPolicy, PropertyIssue, diagnostics};
use super::{
    EdgeTypeSchema, EffectiveOntology, ObjectTypeSchema, SchemaDefinition, Selected,
    ValidationError, ValidationErrorType, ValidationResult, ValidationWarning,
};
use crate::graph::KnowledgeGraphStorage;
use crate::types::{Edge, ObjectMetadata};
use anyhow::{Result, bail};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use std::collections::HashMap;
use std::sync::Arc;

/// Structured strict diagnostics retained in the error chain of a rejected edit.
#[derive(Debug, thiserror::Error)]
#[error("Invalid object properties")]
pub struct InvalidProperties(pub Vec<PropertyIssue>);

/// Schema manager for validating objects and managing schemas at runtime
pub struct SchemaManager {
    storage: Arc<KnowledgeGraphStorage>,
    pub(crate) ontology: RwLock<Arc<EffectiveOntology>>,
}

impl SchemaManager {
    /// Load every persisted definition before making validation available.
    /// Unlike `load_schema`, opening an empty world never creates a schema.
    pub fn new(storage: Arc<KnowledgeGraphStorage>) -> Result<Self> {
        let schemas = storage.load_schemas()?;
        Ok(Self {
            storage,
            ontology: RwLock::new(Arc::new(EffectiveOntology::new(schemas)?)),
        })
    }

    /// Retaining this snapshot never blocks schema replacement or deletion.
    pub fn ontology(&self) -> Arc<EffectiveOntology> {
        self.ontology.read().clone()
    }

    /// Load a schema from storage or create a default if it doesn't exist.
    pub async fn load_schema(&self, name: &str) -> Result<Arc<SchemaDefinition>> {
        let mut current = self.ontology.write();
        if let Some(schema) = current.schema(name) {
            return Ok(schema);
        }
        let persisted = self.storage.get_schema(name)?;
        let create = persisted.is_none();
        let schema = Arc::new(persisted.unwrap_or_else(|| {
            if name == "default" {
                SchemaDefinition::create_default()
            } else {
                SchemaDefinition::new(
                    name.into(),
                    "1.0.0".into(),
                    format!("Auto-generated schema for {name}"),
                )
            }
        }));
        let candidate = current.replacing(name, Some(schema.clone()))?;
        if create {
            self.storage.publish_schema(&current, &candidate, name)?;
        }
        *current = Arc::new(candidate);
        Ok(schema)
    }

    /// Compile before persistence. Publish only after the storage commit.
    pub fn save_schema(&self, schema: &SchemaDefinition) -> Result<()> {
        let mut current = self.ontology.write();
        let candidate = current.replacing(&schema.name, Some(Arc::new(schema.clone())))?;
        self.storage
            .publish_schema(&current, &candidate, &schema.name)?;
        *current = Arc::new(candidate);
        Ok(())
    }

    // A detached preview may reuse the same namespace, version and ID.
    fn preview(&self, schema: &SchemaDefinition) -> Result<Arc<EffectiveOntology>> {
        let current = self.ontology();
        if current.schema(&schema.name).as_deref() == Some(schema) {
            Ok(current)
        } else {
            Ok(Arc::new(EffectiveOntology::try_from(schema.clone())?))
        }
    }

    /// Validate an object against its schema
    pub async fn validate_object(&self, object: &ObjectMetadata) -> Result<ValidationResult> {
        // Preserve this convenience API's default bootstrap in an empty world.
        let ontology = self.validation_ontology().await?;
        let selected = ontology.object(&object.object_type, object.schema_name.as_deref());
        self.validate_object_type(object, selected)
    }

    async fn validation_ontology(&self) -> Result<Arc<EffectiveOntology>> {
        let ontology = self.ontology();
        if !ontology.is_empty() {
            return Ok(ontology);
        }
        self.load_schema("default").await?;
        Ok(self.ontology())
    }

    /// Validate an object against a specific schema
    pub fn validate_object_with_schema(
        &self,
        object: &ObjectMetadata,
        schema: &SchemaDefinition,
    ) -> Result<ValidationResult> {
        self.validate_object_type(
            object,
            self.preview(schema)?
                .object(&object.object_type, Some(&schema.name)),
        )
    }

    fn validate_object_type(
        &self,
        object: &ObjectMetadata,
        definition: Option<Selected<'_, ObjectTypeSchema>>,
    ) -> Result<ValidationResult> {
        let mut result = ValidationResult::valid();
        let object_schema = match definition {
            Some(schema) => schema,
            None => {
                result.add_error(ValidationError {
                    property: "object_type".to_string(),
                    message: format!("Unknown object type: {}", object.object_type),
                    error_type: ValidationErrorType::InvalidValue,
                });
                return Ok(result);
            }
        };

        let Some(properties) = object.properties.as_object() else {
            result.add_error(ValidationError {
                property: "properties".to_string(),
                message: "Object properties must be a JSON object".to_string(),
                error_type: ValidationErrorType::TypeMismatch,
            });
            return Ok(result);
        };
        let normalization =
            object_schema.normalize(properties, NormalizationPolicy::WARNING_ONLY_UNKNOWN);
        for issue in normalization.errors {
            result.add_error(validation_error_from_issue(&issue));
        }
        for issue in normalization.warnings {
            result.add_warning(ValidationWarning {
                property: issue.key().to_string(),
                message: validation_message(&issue),
            });
        }

        Ok(result)
    }

    /// Validate an edge against schema constraints
    pub async fn validate_edge(
        &self,
        edge: &Edge,
        source_object: &ObjectMetadata,
        target_object: &ObjectMetadata,
    ) -> Result<ValidationResult> {
        let ontology = self.validation_ontology().await?;
        Self::validate_edge_type(
            &ontology,
            edge,
            source_object,
            target_object,
            AnchorCheck::New,
        )
    }

    /// Validate an edge against a specific schema
    pub fn validate_edge_with_schema(
        &self,
        edge: &Edge,
        source_object: &ObjectMetadata,
        target_object: &ObjectMetadata,
        schema: &SchemaDefinition,
    ) -> Result<ValidationResult> {
        let preview = self.preview(schema)?;
        // A detached preview must honor the requested binding regardless of
        // the active namespace order.
        if preview
            .edge(edge.edge_type.as_str())
            .is_some_and(|s| s.schema.name != schema.name)
            || ((edge.is_anchored()
                || schema
                    .edge_types
                    .get(edge.edge_type.as_str())
                    .is_some_and(|e| e.rule.is_some()))
                && preview.definitions().count() > 1)
        {
            let detached = EffectiveOntology::try_from(schema.clone())?;
            return Self::validate_edge_type(
                &detached,
                edge,
                source_object,
                target_object,
                AnchorCheck::New,
            );
        }
        Self::validate_edge_type(
            &preview,
            edge,
            source_object,
            target_object,
            AnchorCheck::New,
        )
    }

    fn validate_edge_type(
        ontology: &EffectiveOntology,
        edge: &Edge,
        source_object: &ObjectMetadata,
        target_object: &ObjectMetadata,
        check: AnchorCheck<'_>,
    ) -> Result<ValidationResult> {
        let mut result = ValidationResult::valid();
        let edge_type_str = edge.edge_type.as_str();
        let selected = match ontology.edge(edge_type_str) {
            None if edge.is_anchored() => {
                result.add_error(ValidationError {
                    property: "edge_type".into(),
                    message: format!("Unknown anchored relationship {edge_type_str}"),
                    error_type: ValidationErrorType::InvalidValue,
                });
                return Ok(result);
            }
            Some(schema) => schema,
            None => {
                result.add_warning(ValidationWarning {
                    property: "edge_type".to_string(),
                    message: format!("Edge type '{}' is not defined in schema", edge_type_str),
                });
                return Ok(result);
            }
        };

        let edge_schema = selected.definition;
        let endpoint_errors = if edge.is_anchored() || edge_schema.rule.is_some() {
            ontology
                .check_anchor_endpoints(edge, source_object, target_object, check)
                .err()
                .map(|error| ("anchor", error.to_string()))
                .into_iter()
                .collect()
        } else {
            selected.endpoint_errors(&source_object.object_type, &target_object.object_type)
        };
        for (property, message) in endpoint_errors {
            result.add_error(ValidationError {
                property: property.into(),
                message,
                error_type: ValidationErrorType::InvalidValue,
            });
        }
        // Edge metadata is string-valued. Strict unknown-key policy remains
        // below; preview historically reports only the first failure per field.
        let metadata = serde_json::to_value(&edge.metadata)?;
        let mut previous = None;
        for issue in diagnostics(selected.validator, &edge_schema.properties, &[], &metadata) {
            if (edge_schema.rule.is_none()
                && matches!(issue, PropertyIssue::UnknownProperty { .. }))
                || previous.as_deref() == Some(issue.key())
            {
                continue;
            }
            previous = Some(issue.key().to_owned());
            let mut error = validation_error_from_issue(&issue);
            if edge_schema.rule.is_some() {
                error.property = format!("metadata.{}", error.property);
                error.message = format!("{}: {}", error.property, error.message);
            }
            result.add_error(error);
        }
        if let Some(d) = edge_schema
            .rule
            .as_ref()
            .and_then(|r| r.disclosure.as_ref())
            && edge
                .metadata
                .get(&d.message)
                .is_some_and(|s| s.trim().is_empty())
        {
            result.add_error(ValidationError {
                property: format!("metadata.{}", d.message),
                message: format!("metadata.{}: disclosure message cannot be blank", d.message),
                error_type: ValidationErrorType::InvalidValue,
            });
        }

        Ok(result)
    }

    /// Register a new object type at runtime
    pub async fn register_object_type(
        &self,
        schema_name: &str,
        type_name: &str,
        type_schema: ObjectTypeSchema,
    ) -> Result<()> {
        let mut schema = (*self.load_schema(schema_name).await?).clone();
        schema.add_object_type(type_name.to_string(), type_schema);
        self.save_schema(&schema)?;

        Ok(())
    }

    /// Register a new edge type at runtime
    pub async fn register_edge_type(
        &self,
        schema_name: &str,
        edge_name: &str,
        edge_schema: EdgeTypeSchema,
    ) -> Result<()> {
        let mut schema = (*self.load_schema(schema_name).await?).clone();
        schema.add_edge_type(edge_name.to_string(), edge_schema);
        self.save_schema(&schema)?;

        Ok(())
    }

    /// Look up an `ObjectTypeSchema` synchronously from the cache.
    ///
    /// Returns `None` if the schema or object type is not defined.
    pub fn get_object_type_schema(
        &self,
        schema_name: &str,
        type_name: &str,
    ) -> Option<ObjectTypeSchema> {
        self.ontology()
            .object(type_name, Some(schema_name))
            .map(|s| s.definition.clone())
    }

    /// Strict synchronous validation for mutation boundaries.
    ///
    /// Worlds without definitions intentionally accept schema-less writes.
    /// Otherwise, unknown types and undeclared properties are hard errors.
    pub fn validate_object_cached_strict(&self, object: &ObjectMetadata) -> Result<()> {
        self.validate_object_strict(&self.ontology(), object)
    }

    pub(crate) fn validate_object_strict(
        &self,
        ontology: &EffectiveOntology,
        object: &ObjectMetadata,
    ) -> Result<()> {
        if ontology.is_empty() {
            return Ok(());
        }
        let selected = ontology
            .object(&object.object_type, object.schema_name.as_deref())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Unknown object type '{}' for loaded schemas",
                    object.object_type
                )
            })?;
        for key in object.visibility_overrides.keys() {
            anyhow::ensure!(
                selected.definition.properties.contains_key(key),
                "Visibility override for undeclared property '{key}'"
            );
        }
        let properties = object
            .properties
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Object properties must be a JSON object"))?;
        let normalization = selected.normalize(properties, NormalizationPolicy::STRICT);
        if !normalization.errors.is_empty() {
            let messages = normalization
                .errors
                .iter()
                .map(validation_message)
                .collect::<Vec<_>>();
            return Err(anyhow::Error::new(InvalidProperties(normalization.errors))
                .context(format!("Object validation failed: {}", messages.join("; "))));
        }
        Ok(())
    }

    /// Strict synchronous edge validation against all loaded schemas.
    pub fn validate_edge_cached_strict(
        &self,
        edge: &Edge,
        source: &ObjectMetadata,
        target: &ObjectMetadata,
    ) -> Result<()> {
        self.validate_edge_strict(&self.ontology(), edge, source, target)
    }

    pub(crate) fn validate_edge_strict(
        &self,
        ontology: &EffectiveOntology,
        edge: &Edge,
        source: &ObjectMetadata,
        target: &ObjectMetadata,
    ) -> Result<()> {
        Self::check_edge(ontology, edge, source, target, AnchorCheck::New)
    }

    /// Existing links can continue to reference retired items.
    pub(crate) fn validate_retained_edge(
        &self,
        ontology: &EffectiveOntology,
        edge: &Edge,
        source: &ObjectMetadata,
        target: &ObjectMetadata,
    ) -> Result<()> {
        Self::check_edge(ontology, edge, source, target, AnchorCheck::Retained)
    }

    pub(crate) fn check_edge(
        ontology: &EffectiveOntology,
        edge: &Edge,
        source: &ObjectMetadata,
        target: &ObjectMetadata,
        check: AnchorCheck<'_>,
    ) -> Result<()> {
        if ontology.is_empty() && !edge.is_anchored() {
            return Ok(());
        }
        let selected = ontology.edge(edge.edge_type.as_str()).ok_or_else(|| {
            anyhow::anyhow!(
                "Unknown edge type '{}' for loaded schemas",
                edge.edge_type.as_str()
            )
        })?;
        let validation = Self::validate_edge_type(ontology, edge, source, target, check)?;
        if !validation.valid {
            let messages = validation
                .errors
                .into_iter()
                .map(|error| error.message)
                .collect::<Vec<_>>();
            bail!("Edge validation failed: {}", messages.join("; "));
        }
        let edge_schema = selected.definition;
        let mut unknown = edge
            .metadata
            .keys()
            .filter(|key| !edge_schema.properties.contains_key(*key))
            .cloned()
            .collect::<Vec<_>>();
        if !unknown.is_empty() {
            unknown.sort();
            bail!(
                "Edge validation failed: undeclared properties: {}",
                unknown.join(", ")
            );
        }
        Ok(())
    }

    /// Check whether `type_name` is a valid object type in any cached schema.
    pub fn is_valid_object_type(&self, type_name: &str) -> bool {
        self.ontology().object(type_name, None).is_some()
    }

    /// Check whether `edge_name` is a valid edge type in any cached schema.
    pub fn is_valid_edge_type(&self, edge_name: &str) -> bool {
        self.ontology().edge(edge_name).is_some()
    }

    /// Return a sorted list of all object type names across every cached schema.
    pub fn all_object_type_names(&self) -> Vec<String> {
        self.ontology().object_names().map(str::to_owned).collect()
    }

    /// Return a sorted list of all edge type names across every cached schema.
    pub fn all_edge_type_names(&self) -> Vec<String> {
        self.ontology().edge_names().map(str::to_owned).collect()
    }

    /// List all available schemas
    pub fn list_schemas(&self) -> Result<Vec<String>> {
        self.storage.list_schemas()
    }

    /// Serialize resets with definition publication, including activation.
    pub(crate) fn clear_world(&self) -> Result<()> {
        let mut current = self.ontology.write();
        self.storage.clear_all()?;
        *current = Arc::default();
        Ok(())
    }

    /// Delete a schema
    pub fn delete_schema(&self, name: &str) -> Result<()> {
        let mut current = self.ontology.write();
        let candidate = current.replacing(name, None)?;
        self.storage.publish_schema(&current, &candidate, name)?;
        *current = Arc::new(candidate);
        Ok(())
    }

    /// Get schema statistics
    pub async fn get_schema_stats(&self, schema_name: &str) -> Result<SchemaStats> {
        let schema = self.load_schema(schema_name).await?;

        Ok(SchemaStats {
            name: schema.name.clone(),
            version: schema.version.clone(),
            object_type_count: schema.object_types.len(),
            edge_type_count: schema.edge_types.len(),
            total_properties: schema
                .object_types
                .values()
                .map(|ot| ot.properties.len())
                .sum(),
        })
    }

    /// Validate and coerce `properties` for `object_type` against the cached schema.
    ///
    /// Coercions applied in-place (silently, not in the returned vec):
    /// - `String("42")` → `Number(42)` when the schema declares `Number`
    /// - `String("true"/"false"/"yes"/"no"/"1"/"0")` → `Bool` when the schema declares `Boolean`
    ///
    /// Issues returned for caller action:
    /// - [`PropertyIssue::UnknownObjectType`] — type absent from authoritative cached schemas
    /// - [`PropertyIssue::MissingRequired`] — required key is absent or null
    /// - [`PropertyIssue::TypeMismatch`] — wrong type and no coercion available
    /// - [`PropertyIssue::UnknownProperty`] — key not declared in the schema
    /// - [`PropertyIssue::InvalidEnum`] — string not in the enum's allowed list
    /// - [`PropertyIssue::ValidationFailed`] — length, range, regex, or allowed-value failure
    ///
    /// This is the unbound lookup, as for a new object.
    pub fn validate_and_coerce_properties(
        &self,
        object_type: &str,
        properties: &mut serde_json::Map<String, Value>,
    ) -> Vec<PropertyIssue> {
        self.preflight_properties(object_type, None, properties)
    }

    /// Editor/tool preflight keeps the same binding as the final write.
    pub fn preflight_properties(
        &self,
        object_type: &str,
        binding: Option<&str>,
        properties: &mut serde_json::Map<String, Value>,
    ) -> Vec<PropertyIssue> {
        self.ontology()
            .preflight_properties(object_type, binding, properties)
    }
}

impl EffectiveOntology {
    /// Editor/tool preflight keeps the same binding as the final write.
    pub fn preflight_properties(
        &self,
        object_type: &str,
        binding: Option<&str>,
        properties: &mut serde_json::Map<String, Value>,
    ) -> Vec<PropertyIssue> {
        if self.is_empty() {
            return vec![];
        }
        let Some(selected) = self.object(object_type, binding) else {
            let valid = self
                .object_names()
                .filter(|name| self.object(name, binding).is_some())
                .map(str::to_owned)
                .collect();
            return vec![PropertyIssue::UnknownObjectType {
                object_type: object_type.to_string(),
                valid,
            }];
        };
        let normalization = selected.normalize(properties, NormalizationPolicy::PREFLIGHT);
        *properties = normalization.normalized;
        normalization.errors
    }
}

fn validation_error_from_issue(issue: &PropertyIssue) -> ValidationError {
    let error_type = match issue {
        PropertyIssue::UnknownObjectType { .. } => ValidationErrorType::InvalidValue,
        PropertyIssue::MissingRequired { .. } => ValidationErrorType::MissingRequired,
        PropertyIssue::TypeMismatch { .. } => ValidationErrorType::TypeMismatch,
        PropertyIssue::UnknownProperty { .. } | PropertyIssue::InvalidEnum { .. } => {
            ValidationErrorType::InvalidValue
        }
        PropertyIssue::ValidationFailed { .. } => ValidationErrorType::ValidationRuleFailed,
    };
    ValidationError {
        property: issue.key().to_string(),
        message: validation_message(issue),
        error_type,
    }
}

fn validation_message(issue: &PropertyIssue) -> String {
    match issue {
        PropertyIssue::UnknownObjectType { object_type, valid } => format!(
            "Unknown object type '{object_type}'. Valid types: {}",
            valid.join(", ")
        ),
        PropertyIssue::MissingRequired { key } => format!("Missing required property: {key}"),
        PropertyIssue::TypeMismatch {
            key,
            expected,
            actual,
        } => format!("Property '{key}' has incorrect type. Expected: {expected}, Got: {actual}"),
        PropertyIssue::UnknownProperty { key } => {
            format!("Property '{key}' is not defined in schema")
        }
        PropertyIssue::InvalidEnum {
            key,
            value,
            allowed,
        } => format!(
            "Property '{key}' has invalid value '{value}'. Allowed values: {}",
            allowed.join(", ")
        ),
        PropertyIssue::ValidationFailed { key, message } => {
            format!("Property '{key}' failed validation: {message}")
        }
    }
}

/// Statistics about a schema
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaStats {
    pub name: String,
    pub version: String,
    pub object_type_count: usize,
    pub edge_type_count: usize,
    pub total_properties: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{PropertySchema, PropertyType, ValidationRule};
    use crate::types::ObjectMetadata;
    use tempfile::TempDir;

    fn create_test_schema_manager() -> (SchemaManager, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let storage = Arc::new(KnowledgeGraphStorage::new(temp_dir.path()).unwrap());
        let manager = SchemaManager::new(storage).unwrap();
        (manager, temp_dir)
    }

    #[tokio::test]
    async fn registration_preserves_cached_schema_precedence() {
        let (manager, _temp) = create_test_schema_manager();

        let mut imported = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "Imported schema".to_string(),
        );
        imported.add_object_type(
            "ritual".to_string(),
            ObjectTypeSchema::new("ritual".to_string(), "Imported ritual".to_string())
                .with_property("origin".to_string(), PropertySchema::string("Origin"))
                .with_required_property("origin".to_string()),
        );
        manager.save_schema(&imported).unwrap();

        manager
            .register_object_type(
                "default",
                "ritual",
                ObjectTypeSchema::new("ritual".to_string(), "Default ritual".to_string())
                    .with_property("level".to_string(), PropertySchema::number("Level"))
                    .with_required_property("level".to_string()),
            )
            .await
            .unwrap();

        assert!(
            manager
                .get_object_type_schema("default", "ritual")
                .is_some()
        );
        assert!(
            manager
                .get_object_type_schema("imported_schemas", "ritual")
                .is_some()
        );

        let imported_ritual = ObjectMetadata::new("ritual".to_string(), "Old Rite".to_string())
            .with_property("origin".to_string(), "Archive".to_string());
        manager
            .validate_object_cached_strict(&imported_ritual)
            .unwrap();

        let default_ritual = ObjectMetadata::new("ritual".to_string(), "New Rite".to_string())
            .with_schema("default".to_string())
            .with_json_property("level".to_string(), serde_json::json!(2));
        manager
            .validate_object_cached_strict(&default_ritual)
            .unwrap();
    }

    #[test]
    fn preflight_recurses_and_applies_rules_before_persistence() {
        let (manager, _temp) = create_test_schema_manager();
        let nested = HashMap::from([(
            "alias".to_string(),
            PropertySchema::string("alias").with_validation(ValidationRule::required()),
        )]);
        let mut schema = SchemaDefinition::new(
            "imported_schemas".to_string(),
            "1.0.0".to_string(),
            "test".to_string(),
        );
        schema.add_object_type(
            "record".to_string(),
            ObjectTypeSchema::new("record".to_string(), "Record".to_string())
                .with_property(
                    "profile".to_string(),
                    PropertySchema::new(PropertyType::Object(nested), "profile".to_string()),
                )
                .with_property(
                    "score".to_string(),
                    PropertySchema::number("score")
                        .with_validation(ValidationRule::new().with_value_range(None, Some(5.0))),
                ),
        );
        manager.save_schema(&schema).unwrap();
        let mut properties = serde_json::json!({ "profile": {}, "score": "9" })
            .as_object()
            .unwrap()
            .clone();

        let issues = manager.validate_and_coerce_properties("record", &mut properties);

        assert_eq!(properties["score"], serde_json::json!(9.0));
        assert_eq!(
            issues.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec![
                "required property 'profile.alias' is missing",
                "property 'score': maximum value is 5",
            ]
        );
    }

    #[tokio::test]
    async fn preflight_unknown_type_is_schema_less_only_when_cache_is_empty() {
        let (manager, _temp) = create_test_schema_manager();
        let mut properties = serde_json::Map::new();
        assert!(
            manager
                .validate_and_coerce_properties("unknown", &mut properties)
                .is_empty()
        );

        manager.load_schema("default").await.unwrap();
        let issues = manager.validate_and_coerce_properties("unknown", &mut properties);
        assert!(matches!(
            issues.as_slice(),
            [PropertyIssue::UnknownObjectType { object_type, valid }]
                if object_type == "unknown" && valid.windows(2).all(|pair| pair[0] <= pair[1])
        ));
    }
}
