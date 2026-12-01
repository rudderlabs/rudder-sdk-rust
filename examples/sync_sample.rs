use rudderanalytics::message::{Message, Track};
use rudderanalytics::SyncRudderAnalytics;
use serde_json::json;

fn main() {
    let rudder_analytics = SyncRudderAnalytics::load(
        "YOUR_WRITE_KEY".to_string(),
        "https://YOUR_DATA_PLANE_URL".to_string(),
    );

    let track_msg = Message::Track(Track {
        user_id: Some("sample_user_id".to_string()),
        event: "Sync Track Event".to_owned(),
        properties: Some(json!({
            "source": "sync-example",
        })),
        ..Default::default()
    });

    rudder_analytics
        .send(&track_msg)
        .expect("Sync track call failed to send data to RudderStack");
}
