//! Small legacy JSONL records. Location text and explicit edges are independent inputs.
use serde_json::{Value, json};

pub const WARDEN: &str = "Warden Mira Reed";
pub const VAULT: &str = "Copper Vault";

pub fn definitions() -> [Value; 2] {
    let text = json!({"type":"string"});
    let location =
        json!({"type":"string","relationship":{"edgeType":"located_in","targetType":"location"}});
    [
        json!({"name":"add_npc","properties":{
            "name":text, "role":text, "description":text, "status":text, "currentLocation":location
        }}),
        json!({"name":"add_location","properties":{
            "name":text, "type":text, "description":text, "status":text, "locatedIn":location,
            "parent":{"type":"string","relationship":{"edgeType":"a_part_of","targetType":"location"}},
            "visitor":{"type":"string","relationship":{"edgeType":"present_in"}}
        }}),
    ]
}

pub fn warden(text: Option<&str>) -> Value {
    let mut row = json!({
        "entitytype":"node", "id":"warden", "nodetype":"npc",
        "properties": {"name":WARDEN, "role":"Warden of Windport", "status":"active",
                       "description":"Keeps the tidal clock running."}
    });
    if let Some(text) = text {
        row["properties"]["currentLocation"] = json!(text);
    }
    row
}

pub fn place(name: &str) -> Value {
    json!({
        "entitytype":"node", "id":format!("place-{name}"), "nodetype":"location",
        "properties":{"name":name, "type":"site", "status":"active", "description":"A tidal station."}
    })
}

pub fn edge(from: &str, label: &str, to: &str) -> Value {
    json!({"entitytype":"edge", "from":from, "to":to, "edgeType":label})
}
