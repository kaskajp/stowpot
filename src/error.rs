#[derive(thiserror::Error, Debug)]
pub(crate) enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("field `{field}` {reason}")]
    InvalidField { field: String, reason: &'static str },
    #[error("request body is too large")]
    TooLarge,
    #[error("expected {0}")]
    UnsupportedMediaType(&'static str),
    #[error("a valid bearer token is required")]
    Unauthenticated,
    #[error("{0}")]
    Forbidden(&'static str),
    #[error("item not found")]
    NotFound,
    #[error("user not found")]
    UserNotFound,
    #[error("content type not found")]
    TypeNotFound,
    #[error("asset not found")]
    AssetNotFound,
    #[error("import session not found")]
    ImportNotFound,
    #[error("requested byte range cannot be served")]
    RangeNotSatisfiable(u64),
    #[error("token not found")]
    TokenNotFound,
    #[error("{0}")]
    Conflict(&'static str),
    #[error("upload offset is stale")]
    UploadOffset(i64),
    #[error("upload body could not be read")]
    UploadBody,
    #[error("upload chunk exceeded its time limit")]
    UploadTimeout,
    #[error("too many upload chunks in progress")]
    UploadBusy,
    #[error("too many pending pairing requests")]
    PairingBusy,
    #[error("storage location is unavailable")]
    StorageUnavailable,
    #[error("storage location has insufficient space")]
    StorageFull,
    #[error("personal workspace storage quota exceeded")]
    QuotaExceeded,
    #[error("identity provider is unavailable")]
    IdentityProviderUnavailable,
    #[error("stored bytes disagree with the committed upload offset")]
    StorageInconsistent,
    #[error("storage operation failed")]
    Storage(#[from] std::io::Error),
    #[error("database operation failed")]
    Database(#[source] sqlx::Error),
    #[error("could not encode item content")]
    Serialization(#[from] serde_json::Error),
    #[error("could not generate a credential")]
    Entropy,
}

impl Error {
    pub(crate) fn public_body(&self) -> serde_json::Value {
        let mut details = serde_json::json!({ "code": self.code(), "message": self.to_string() });
        if let Self::InvalidField { field, .. } = self {
            details["field"] = serde_json::Value::String(field.clone());
        }
        if let Self::UploadOffset(offset) = self {
            details["uploaded_bytes"] = serde_json::Value::from(*offset);
        }
        serde_json::json!({ "error": details })
    }

    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_request",
            Self::InvalidField { .. } => "invalid_field",
            Self::TooLarge => "payload_too_large",
            Self::UnsupportedMediaType(_) => "unsupported_media_type",
            Self::Unauthenticated => "unauthenticated",
            Self::Forbidden(_) => "forbidden",
            Self::NotFound
            | Self::UserNotFound
            | Self::TypeNotFound
            | Self::AssetNotFound
            | Self::ImportNotFound
            | Self::TokenNotFound => "not_found",
            Self::Conflict(_) => "conflict",
            Self::RangeNotSatisfiable(_) => "range_not_satisfiable",
            Self::UploadOffset(_) => "upload_offset",
            Self::UploadBody => "invalid_upload_body",
            Self::UploadTimeout => "upload_timeout",
            Self::PairingBusy => "pairing_busy",
            Self::UploadBusy => "upload_busy",
            Self::StorageUnavailable => "storage_unavailable",
            Self::StorageFull => "storage_full",
            Self::QuotaExceeded => "quota_exceeded",
            Self::IdentityProviderUnavailable => "identity_provider_unavailable",
            Self::StorageInconsistent | Self::Storage(_) => "storage_error",
            Self::Database(_) | Self::Serialization(_) | Self::Entropy => "internal_error",
        }
    }

    pub(crate) fn report(&self) {
        match self {
            Self::Database(error) => {
                let sqlstate = error.as_database_error().and_then(|error| error.code());
                tracing::error!(?sqlstate, "database operation failed");
            }
            Self::Serialization(_) => tracing::error!("content serialization failed"),
            Self::Entropy => tracing::error!("credential entropy source unavailable"),
            Self::Storage(error) => {
                tracing::error!(kind = ?error.kind(), "storage operation failed")
            }
            Self::StorageInconsistent => {
                tracing::error!("asset file is shorter than its committed offset")
            }
            _ => {}
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if error.as_database_error().and_then(|e| e.code()).as_deref() == Some("SP507") {
            return Self::QuotaExceeded;
        }
        Self::Database(error)
    }
}
