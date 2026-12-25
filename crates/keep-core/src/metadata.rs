pub const MAX_METADATA_KEYS: usize = 16;

pub const MAX_METADATA_KEY_BYTES: usize = 64;

pub const MAX_METADATA_VALUE_BYTES: usize = 1024;

pub fn check_metadata(
    what: &str,
    values: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    if values.len() > MAX_METADATA_KEYS {
        return Err(format!("{what} has more than {MAX_METADATA_KEYS} keys"));
    }
    for (k, v) in values {
        if k.trim().is_empty() || k.len() > MAX_METADATA_KEY_BYTES {
            return Err(format!(
                "{what} keys must be 1 to {MAX_METADATA_KEY_BYTES} bytes"
            ));
        }
        if v.len() > MAX_METADATA_VALUE_BYTES {
            return Err(format!(
                "{what} values must be at most {MAX_METADATA_VALUE_BYTES} bytes"
            ));
        }
    }
    Ok(())
}
