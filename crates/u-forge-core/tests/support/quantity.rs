//! A custom string field shared by import, agent and desktop edit tests.
//! The built-in asset quantity is numeric; custom schemas need not be.
use u_forge_core::{ObjectTypeSchema, PropertySchema, SchemaDefinition};

pub fn schema() -> SchemaDefinition {
    let mut schema = SchemaDefinition::new("imported_schemas".into(), "1".into(), String::new());
    schema.add_object_type(
        "currency".into(),
        ObjectTypeSchema::new("currency".into(), String::new())
            .with_property("quantity".into(), PropertySchema::string("quantity")),
    );
    schema
}
