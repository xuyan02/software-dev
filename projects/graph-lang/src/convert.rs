use data_core::Value;

pub fn to_data(value: &serde_json::Value) -> Result<Value, String> {
    Value::from_json(value).map_err(|error| error.to_string())
}

pub fn from_data(value: &Value) -> Result<serde_json::Value, String> {
    value.to_json().map_err(|error| error.to_string())
}
