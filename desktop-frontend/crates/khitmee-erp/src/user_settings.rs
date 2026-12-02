//! Per-user DocType view settings shared with Frappe Desk.

use crate::{ErpClient, ErpError, ErpResult};
use serde_json::{json, Map, Value};

const GET_USER_SETTINGS: &str = "frappe.model.utils.user_settings.get";
const SAVE_USER_SETTINGS: &str = "frappe.model.utils.user_settings.save";

impl ErpClient {
    pub fn get_user_settings(&self, doctype: &str) -> ErpResult<Map<String, Value>> {
        let settings = self.get_method(GET_USER_SETTINGS, &[("doctype", doctype)])?;
        decode_settings(settings)
    }

    /// Save the supplied top-level keys. Frappe replaces the full value of each
    /// key, so merge a view's existing keys before saving updates to that view.
    pub fn save_user_settings(
        &self,
        doctype: &str,
        settings: &Map<String, Value>,
    ) -> ErpResult<()> {
        self.post_method(
            SAVE_USER_SETTINGS,
            &json!({
                "doctype": doctype,
                "user_settings": serde_json::to_string(settings)?,
            }),
        )?;
        Ok(())
    }
}

fn decode_settings(settings: Value) -> ErpResult<Map<String, Value>> {
    let settings = match settings {
        Value::String(encoded) => serde_json::from_str(&encoded)?,
        value => value,
    };
    match settings {
        Value::Object(settings) => Ok(settings),
        _ => Err(Box::new(ErpError("Expected a Desk user settings object".into()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_frappe_json_string_and_object_responses() {
        let settings = json!({"List": {"sort_by": "modified"}, "last_view": "List"});
        let expected = settings.as_object().unwrap();
        assert_eq!(&decode_settings(json!(settings.to_string())).unwrap(), expected);
        assert_eq!(&decode_settings(settings.clone()).unwrap(), expected);
        assert!(decode_settings(json!("[]")).is_err());
    }
}
