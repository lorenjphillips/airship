pub fn unavailable() -> serde_json::Value {
    serde_json::json!({"account":null,"plan":null,"observed_at":null,"source":"unavailable","windows":[]})
}
