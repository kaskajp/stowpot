use crate::error::Error;

const MAX_IDEMPOTENCY_KEY_LEN: usize = 128;

pub(crate) fn validate_idempotency_key(key: Option<&str>) -> Result<Option<&str>, Error> {
    if let Some(key) = key
        && (key.is_empty()
            || key.len() > MAX_IDEMPOTENCY_KEY_LEN
            || !key.bytes().all(|byte| byte.is_ascii_graphic()))
    {
        return Err(Error::Invalid(
            "idempotency key must be 1 to 128 visible ASCII bytes",
        ));
    }
    Ok(key)
}
