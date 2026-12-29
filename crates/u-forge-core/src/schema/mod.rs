//! Schema system: definition types, runtime manager, JSON ingestion.
mod anchor;
pub(crate) use anchor::{AnchorCheck, AnchorIndex};
pub use anchor::{AnchorDefinition, AnchoredRelationship};
mod compiled;
mod definition;
mod ingestion;
mod manager;
mod narrative;
pub use narrative::{Disclosure, EdgeRule, Endpoint, Outgoing, ParentDirection, Visibility};
mod ontology;
pub mod package;
mod relationship;
pub(crate) mod validation;

pub use definition::{
    Cardinality, EdgeTypeSchema, ObjectTypeSchema, PropertySchema, PropertyType,
    RelationshipDefinition, SchemaDefinition, ValidationError, ValidationErrorType,
    ValidationResult, ValidationRule, ValidationWarning,
};
pub use ingestion::SchemaIngestion;
pub use manager::{InvalidProperties, SchemaManager, SchemaStats};
pub use ontology::{EffectiveOntology, Selected};
pub use relationship::IdField;
pub use validation::PropertyIssue;
