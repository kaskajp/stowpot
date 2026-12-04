use crate::error::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery<I> {
    pub(crate) cursor: Option<I>,
    pub(crate) limit: Option<u16>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct Page<T, I> {
    pub(crate) items: Vec<T>,
    pub(crate) next_cursor: Option<I>,
}

impl<T, I> Page<T, I> {
    pub(crate) fn from_rows(mut items: Vec<T>, limit: u16, id: impl Fn(&T) -> I) -> Self {
        let more = items.len() > usize::from(limit);
        items.truncate(usize::from(limit));
        let next_cursor = if more { items.last().map(id) } else { None };
        Self { items, next_cursor }
    }
}

pub(crate) fn page_limit(limit: Option<u16>) -> Result<u16, Error> {
    match limit.unwrap_or(50) {
        n @ 1..=100 => Ok(n),
        _ => Err(Error::Invalid("limit must be between 1 and 100")),
    }
}
