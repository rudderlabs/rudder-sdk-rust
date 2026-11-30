use crate::message::{Alias, Batch, BatchMessage, Group, Identify, Page, Screen, Track};
use crate::ruddermessage::{
    Alias as Rudderalias, Batch as Rudderbatch, BatchMessage as Rudderbatchmessage,
    Group as Ruddergroup, Identify as Rudderidentify, Page as Rudderpage, Ruddermessage,
    Screen as Rudderscreen, Track as Ruddertrack,
};
use chrono::prelude::*;
use rand::RngCore;
use serde_json::{json, Value};

const NAME: &str = "RudderStack Rust SDK";
const VERSION: &str = env!("CARGO_PKG_VERSION");
static RESERVED_KEYS: [&str; 1] = ["library"];
const CHANNEL: &str = "server";

/// Use a non-empty caller-supplied `messageId` unchanged, or generate one.
///
/// The result is computed once per `send`, before the first attempt, so every
/// retry of that send carries the same value.
pub(crate) fn resolve_message_id(caller_message_id: &Option<String>) -> String {
    match caller_message_id {
        Some(id) if !id.is_empty() => id.clone(),
        _ => generate_message_id(),
    }
}

/// Generate an RFC 4122 version-4 UUID string for stable event identity across retries.
pub(crate) fn generate_message_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn merge(a: &mut Value, b: Value) {
    match (a, b) {
        (a @ &mut Value::Object(_), Value::Object(b)) => {
            let a = a.as_object_mut().unwrap();
            for (k, v) in b {
                merge(a.entry(k).or_insert(Value::Null), v);
            }
        }
        (a, b) => *a = b,
    }
}

/// Check if any reserved keyword is present in a given context object.
pub fn check_reserved_keywords_conflict(context: Value) -> bool {
    let Some(map) = context.as_object() else {
        return false;
    };
    map.keys().any(|k| RESERVED_KEYS.contains(&k.as_str()))
}

fn get_default_context() -> Value {
    json!({
        "library": {
            "name": NAME,
            "version": VERSION
        }
    })
}

pub fn parse_identify(msg: &Identify) -> Ruddermessage {
    let mut modified_context = get_default_context();
    merge(&mut modified_context, msg.context.clone().unwrap_or(json!({})));

    let sent_at = Utc::now();
    let original_timestamp = msg.original_timestamp.or(Some(sent_at));

    Ruddermessage::Identify(Rudderidentify {
        message_id: resolve_message_id(&msg.message_id),
        user_id: msg.user_id.clone(),
        anonymous_id: msg.anonymous_id.clone(),
        traits: msg.traits.clone(),
        original_timestamp,
        sent_at: Some(sent_at),
        integrations: msg.integrations.clone(),
        context: Some(modified_context),
        r#type: String::from("identify"),
        channel: CHANNEL.to_string(),
    })
}

pub fn parse_track(msg: &Track) -> Ruddermessage {
    let mut modified_context = get_default_context();
    merge(&mut modified_context, msg.context.clone().unwrap_or(json!({})));

    let sent_at = Utc::now();
    let original_timestamp = msg.original_timestamp.or(Some(sent_at));

    Ruddermessage::Track(Ruddertrack {
        message_id: resolve_message_id(&msg.message_id),
        user_id: msg.user_id.clone(),
        anonymous_id: msg.anonymous_id.clone(),
        event: msg.event.clone(),
        properties: msg.properties.clone(),
        original_timestamp,
        sent_at: Some(sent_at),
        integrations: msg.integrations.clone(),
        context: Some(modified_context),
        r#type: String::from("track"),
        channel: CHANNEL.to_string(),
    })
}

pub fn parse_page(msg: &Page) -> Ruddermessage {
    let mut modified_context = get_default_context();
    merge(&mut modified_context, msg.context.clone().unwrap_or(json!({})));

    let sent_at = Utc::now();
    let original_timestamp = msg.original_timestamp.or(Some(sent_at));

    Ruddermessage::Page(Rudderpage {
        message_id: resolve_message_id(&msg.message_id),
        user_id: msg.user_id.clone(),
        anonymous_id: msg.anonymous_id.clone(),
        name: msg.name.clone(),
        properties: msg.properties.clone(),
        original_timestamp,
        sent_at: Some(sent_at),
        integrations: msg.integrations.clone(),
        context: Some(modified_context),
        r#type: String::from("page"),
        channel: CHANNEL.to_string(),
    })
}

pub fn parse_screen(msg: &Screen) -> Ruddermessage {
    let mut modified_context = get_default_context();
    merge(&mut modified_context, msg.context.clone().unwrap_or(json!({})));

    let sent_at = Utc::now();
    let original_timestamp = msg.original_timestamp.or(Some(sent_at));

    Ruddermessage::Screen(Rudderscreen {
        message_id: resolve_message_id(&msg.message_id),
        user_id: msg.user_id.clone(),
        anonymous_id: msg.anonymous_id.clone(),
        name: msg.name.clone(),
        properties: msg.properties.clone(),
        original_timestamp,
        sent_at: Some(sent_at),
        integrations: msg.integrations.clone(),
        context: Some(modified_context),
        r#type: String::from("screen"),
        channel: CHANNEL.to_string(),
    })
}

pub fn parse_group(msg: &Group) -> Ruddermessage {
    let mut modified_context = get_default_context();
    merge(&mut modified_context, msg.context.clone().unwrap_or(json!({})));

    let sent_at = Utc::now();
    let original_timestamp = msg.original_timestamp.or(Some(sent_at));

    Ruddermessage::Group(Ruddergroup {
        message_id: resolve_message_id(&msg.message_id),
        user_id: msg.user_id.clone(),
        anonymous_id: msg.anonymous_id.clone(),
        group_id: msg.group_id.clone(),
        traits: msg.traits.clone(),
        original_timestamp,
        sent_at: Some(sent_at),
        integrations: msg.integrations.clone(),
        context: Some(modified_context),
        r#type: String::from("group"),
        channel: CHANNEL.to_string(),
    })
}

pub fn parse_alias(msg: &Alias) -> Ruddermessage {
    let mut modified_context = get_default_context();
    merge(&mut modified_context, msg.context.clone().unwrap_or(json!({})));

    let sent_at = Utc::now();
    let original_timestamp = msg.original_timestamp.or(Some(sent_at));

    Ruddermessage::Alias(Rudderalias {
        message_id: resolve_message_id(&msg.message_id),
        user_id: msg.user_id.clone(),
        previous_id: msg.previous_id.clone(),
        traits: msg.traits.clone(),
        original_timestamp,
        sent_at: Some(sent_at),
        integrations: msg.integrations.clone(),
        context: Some(modified_context),
        r#type: String::from("alias"),
        channel: CHANNEL.to_string(),
    })
}

pub fn parse_batch(msg: &Batch) -> Ruddermessage {
    let default_context = get_default_context();
    let batch_context = msg.context.clone().unwrap_or(json!({}));

    let sent_at = Utc::now();
    let original_timestamp = msg.original_timestamp.or(Some(sent_at));

    let mut batch: Vec<Rudderbatchmessage> = Vec::with_capacity(msg.batch.len());

    for item in &msg.batch {
        match item {
            BatchMessage::Identify(a_) => {
                let event_context: Value = a_.context.clone().unwrap_or(json!({}));
                let mut final_context: Value = batch_context.clone();
                merge(&mut final_context, event_context);
                merge(&mut final_context, default_context.clone());

                batch.push(Rudderbatchmessage::Identify(Rudderidentify {
                    message_id: resolve_message_id(&a_.message_id),
                    user_id: a_.user_id.clone(),
                    anonymous_id: a_.anonymous_id.clone(),
                    traits: a_.traits.clone(),
                    original_timestamp,
                    sent_at: Some(sent_at),
                    integrations: a_.integrations.clone(),
                    context: Some(final_context),
                    r#type: String::from("identify"),
                    channel: CHANNEL.to_string(),
                }));
            }
            BatchMessage::Track(a_) => {
                let event_context: Value = a_.context.clone().unwrap_or(json!({}));
                let mut final_context: Value = batch_context.clone();
                merge(&mut final_context, event_context);
                merge(&mut final_context, default_context.clone());

                batch.push(Rudderbatchmessage::Track(Ruddertrack {
                    message_id: resolve_message_id(&a_.message_id),
                    user_id: a_.user_id.clone(),
                    anonymous_id: a_.anonymous_id.clone(),
                    event: a_.event.clone(),
                    properties: a_.properties.clone(),
                    original_timestamp,
                    sent_at: Some(sent_at),
                    integrations: a_.integrations.clone(),
                    context: Some(final_context),
                    r#type: String::from("track"),
                    channel: CHANNEL.to_string(),
                }));
            }
            BatchMessage::Page(a_) => {
                let event_context: Value = a_.context.clone().unwrap_or(json!({}));
                let mut final_context: Value = batch_context.clone();
                merge(&mut final_context, event_context);
                merge(&mut final_context, default_context.clone());

                batch.push(Rudderbatchmessage::Page(Rudderpage {
                    message_id: resolve_message_id(&a_.message_id),
                    user_id: a_.user_id.clone(),
                    anonymous_id: a_.anonymous_id.clone(),
                    name: a_.name.clone(),
                    properties: a_.properties.clone(),
                    original_timestamp,
                    sent_at: Some(sent_at),
                    integrations: a_.integrations.clone(),
                    context: Some(final_context),
                    r#type: String::from("page"),
                    channel: CHANNEL.to_string(),
                }));
            }
            BatchMessage::Screen(a_) => {
                let event_context: Value = a_.context.clone().unwrap_or(json!({}));
                let mut final_context: Value = batch_context.clone();
                merge(&mut final_context, event_context);
                merge(&mut final_context, default_context.clone());

                batch.push(Rudderbatchmessage::Screen(Rudderscreen {
                    message_id: resolve_message_id(&a_.message_id),
                    user_id: a_.user_id.clone(),
                    anonymous_id: a_.anonymous_id.clone(),
                    name: a_.name.clone(),
                    properties: a_.properties.clone(),
                    original_timestamp,
                    sent_at: Some(sent_at),
                    integrations: a_.integrations.clone(),
                    context: Some(final_context),
                    r#type: String::from("screen"),
                    channel: CHANNEL.to_string(),
                }));
            }
            BatchMessage::Group(a_) => {
                let event_context: Value = a_.context.clone().unwrap_or(json!({}));
                let mut final_context: Value = batch_context.clone();
                merge(&mut final_context, event_context);
                merge(&mut final_context, default_context.clone());

                batch.push(Rudderbatchmessage::Group(Ruddergroup {
                    message_id: resolve_message_id(&a_.message_id),
                    user_id: a_.user_id.clone(),
                    anonymous_id: a_.anonymous_id.clone(),
                    group_id: a_.group_id.clone(),
                    traits: a_.traits.clone(),
                    original_timestamp,
                    sent_at: Some(sent_at),
                    integrations: a_.integrations.clone(),
                    context: Some(final_context),
                    r#type: String::from("group"),
                    channel: CHANNEL.to_string(),
                }));
            }
            BatchMessage::Alias(a_) => {
                let event_context: Value = a_.context.clone().unwrap_or(json!({}));
                let mut final_context: Value = batch_context.clone();
                merge(&mut final_context, event_context);
                merge(&mut final_context, default_context.clone());

                batch.push(Rudderbatchmessage::Alias(Rudderalias {
                    message_id: resolve_message_id(&a_.message_id),
                    user_id: a_.user_id.clone(),
                    previous_id: a_.previous_id.clone(),
                    traits: a_.traits.clone(),
                    original_timestamp,
                    sent_at: Some(sent_at),
                    integrations: a_.integrations.clone(),
                    context: Some(final_context),
                    r#type: String::from("alias"),
                    channel: CHANNEL.to_string(),
                }));
            }
        }
    }

    Ruddermessage::Batch(Rudderbatch {
        batch,
        integrations: msg.integrations.clone(),
        context: Some(batch_context),
        r#type: String::from("batch"),
        original_timestamp,
        sent_at: Some(sent_at),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_message_id_keeps_non_empty_caller_value_and_generates_otherwise() {
        // Fixture: caller_message_id_is_preserved (SDK-RUST-ASYNC-013)
        assert_eq!(
            resolve_message_id(&Some("caller-message-1".to_string())),
            "caller-message-1"
        );
        let generated = resolve_message_id(&None);
        assert_eq!(generated.len(), 36);
        assert_ne!(resolve_message_id(&Some(String::new())), "");
    }
}
