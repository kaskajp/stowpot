use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};
use uuid::Uuid;

macro_rules! id {
    ($name:ident) => {
        #[derive(
            Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize, sqlx::Type,
        )]
        #[serde(transparent)]
        #[sqlx(transparent)]
        pub struct $name(Uuid);

        impl $name {
            pub(crate) fn generate() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl From<Uuid> for $name {
            fn from(value: Uuid) -> Self {
                Self(value)
            }
        }

        impl From<$name> for Uuid {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                value.parse().map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }
    };
}

id!(CmsId);
id!(UserId);
id!(TokenId);
id!(ItemId);
id!(ContentTypeId);
id!(AssetId);
id!(ScanClaimId);
id!(ThumbnailClaimId);
id!(ImageEnrichmentClaimId);
id!(ExtractionClaimId);
id!(OcrClaimId);
id!(AudioClaimId);
id!(AudioRenditionId);
id!(VideoClaimId);
id!(VideoVariantId);
id!(PurgeClaimId);
id!(AuditEventId);
id!(MediaGrantId);
id!(AssetSeriesId);
id!(OAuthInvitationId);
