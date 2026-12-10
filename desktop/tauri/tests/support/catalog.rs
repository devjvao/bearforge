use serde_json::{Value, json};
use std::{fs, path::Path};

/// Fill a valid catalog with portable records, leaving the requested number of serialized bytes.
pub fn fill_catalog(data: &Path, spare: usize) {
    let path = data.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let target = 2 * 1024 * 1024 - spare;
    let record = json!({"origin": "https://example.invalid/team/registered.git"});
    state["repositories"]["fixture-000000"] = record.clone();
    let first = serde_json::to_vec_pretty(&state).unwrap().len();
    state["repositories"]["fixture-000001"] = record.clone();
    let second = serde_json::to_vec_pretty(&state).unwrap().len();
    let row_size = second - first;
    let count = (target - second) / row_size;
    for i in 2..2 + count {
        state["repositories"][format!("fixture-{i:06}")] = record.clone();
    }
    let remainder = target - second - count * row_size;
    state["repositories"]["fixture-000000"]["origin"] = Value::String(format!(
        "{}{}",
        record["origin"].as_str().unwrap(),
        "x".repeat(remainder)
    ));
    let bytes = serde_json::to_vec_pretty(&state).unwrap();
    assert_eq!(bytes.len(), target);
    fs::write(path, bytes).unwrap();
}
