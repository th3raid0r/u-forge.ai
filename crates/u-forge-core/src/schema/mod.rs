//! Schema system: definition types, runtime manager, JSON ingestion.
mod compiled;
mod definition;
mod ingestion;
mod manager;
mod ontology;
pub(crate) mod validation;

pub use definition::{
    Cardinality, EdgeTypeSchema, ObjectTypeSchema, PropertySchema, PropertyType,
    RelationshipDefinition, SchemaDefinition, ValidationError, ValidationErrorType,
    ValidationResult, ValidationRule, ValidationWarning,
};
pub use ingestion::SchemaIngestion;
pub use manager::{SchemaManager, SchemaStats};
pub use ontology::{EffectiveOntology, IdField, Selected};
pub use validation::PropertyIssue;
