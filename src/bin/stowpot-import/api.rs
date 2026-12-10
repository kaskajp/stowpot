use crate::session::{ImportId, Uploaded};
use anyhow::{Context, ensure};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{net::Ipv4Addr, time::Duration};
use stowpot::ids::{AssetId, ItemId};

const UPLOAD_RETRY_DELAYS_MS: [u64; 7] = [125, 250, 500, 1000, 2000, 4000, 8000];

pub(super) struct Api {
    base: Url,
    client: Client,
    token: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Uploading,
    Quarantined,
    Ready,
    Rejected,
    ScanFailed,
}

#[derive(Deserialize)]
pub(super) struct Asset {
    pub(super) id: AssetId,
    pub(super) item_id: ItemId,
    pub(super) size_bytes: u64,
    pub(super) uploaded_bytes: u64,
    pub(super) status: Status,
}

#[derive(Deserialize)]
struct Item {
    id: ItemId,
}

#[derive(Deserialize)]
struct Locations {
    locations: Vec<Location>,
}

#[derive(Deserialize)]
struct Location {
    name: String,
}

impl Api {
    pub(super) fn new(mut base: Url, token: String) -> anyhow::Result<Self> {
        let is_loopback = base.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host == "[::1]"
                || host
                    .parse::<Ipv4Addr>()
                    .is_ok_and(|address| address.is_loopback())
        });
        ensure!(
            base.scheme() == "https" || (base.scheme() == "http" && is_loopback),
            "use an HTTPS API URL or a loopback HTTP address"
        );
        ensure!(
            base.has_host()
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "the API URL must omit credentials, query parameters, and fragments"
        );
        if !base.path().ends_with('/') {
            base.path_segments_mut()
                .map_err(|_| anyhow::anyhow!("invalid API URL path"))?
                .push("");
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90))
            .build()?;
        Ok(Self {
            base,
            client,
            token,
        })
    }

    pub(super) fn base(&self) -> &Url {
        &self.base
    }

    pub(super) async fn check_location(&self, desired: &str) -> anyhow::Result<()> {
        let request = self.request(Method::GET, "v1/storage-locations")?;
        let locations: Locations = Self::send(request, "list storage locations").await?;
        ensure!(
            locations
                .locations
                .iter()
                .any(|location| location.name == desired),
            "unknown storage location {desired:?}"
        );
        Ok(())
    }

    pub(super) async fn open_import(&self, id: &ImportId) -> anyhow::Result<()> {
        let request = self.request(Method::PUT, &format!("v1/imports/{id}"))?;
        Self::expect_no_content(request, "open folder import").await
    }

    pub(super) async fn register_import_file(
        &self,
        id: &ImportId,
        relative_path: &str,
        asset_id: AssetId,
    ) -> anyhow::Result<()> {
        let request = self
            .request(Method::PUT, &format!("v1/imports/{id}/files"))?
            .json(&json!({"relative_path":relative_path,"asset_id":asset_id}));
        Self::expect_no_content(request, "register import file").await
    }

    pub(super) async fn begin(
        &self,
        filename: &str,
        relative_path: &str,
        size: u64,
        storage_location: &str,
        key: &str,
    ) -> anyhow::Result<Asset> {
        let title: String = filename.chars().take(200).collect();
        let request = self
            .request(Method::POST, "v1/items")?
            .header("Idempotency-Key", key)
            .json(&json!({
                "title": title.trim(),
                "content": {"format": "json", "value": {"source_path": relative_path}}
            }));
        let item: Item = Self::send(request, "create item").await?;
        let request = self
            .request(Method::POST, &format!("v1/items/{}/assets", item.id))?
            .header("Idempotency-Key", key)
            .json(&json!({
                "filename": filename, "size_bytes": size, "storage_location": storage_location
            }));
        let asset: Asset = Self::send(request, "begin asset upload").await?;
        ensure!(asset.item_id == item.id, "invalid asset response item ID");
        Ok(asset)
    }

    pub(super) async fn get_uploaded(&self, uploaded: Uploaded) -> anyhow::Result<Asset> {
        self.find_uploaded(uploaded)
            .await?
            .context("the previously uploaded asset was not found")
    }

    pub(super) async fn find_uploaded(&self, uploaded: Uploaded) -> anyhow::Result<Option<Asset>> {
        let request = self.request(Method::GET, &format!("v1/assets/{}", uploaded.asset_id))?;
        let operation = "check previously uploaded asset";
        let response = Self::response(request, operation).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let asset: Asset = Self::decode(response, operation).await?;
        ensure!(
            asset.id == uploaded.asset_id
                && asset.item_id == uploaded.item_id
                && asset.status != Status::Uploading,
            "the asset no longer matches the completed checkpoint"
        );
        Ok(Some(asset))
    }

    pub(super) async fn chunk(
        &self,
        asset: &Asset,
        chunk: Vec<u8>,
        sha256: [u8; 32],
    ) -> anyhow::Result<Asset> {
        let expected = asset.uploaded_bytes + chunk.len() as u64;
        let request = self
            .request(Method::PATCH, &format!("v1/assets/{}", asset.id))?
            .header("Content-Type", "application/octet-stream")
            .header("Upload-Offset", asset.uploaded_bytes)
            .header("Upload-SHA256", hex::encode(sha256))
            .header("Stowpot-Upload-Class", "bulk")
            .body(chunk);
        let updated: Asset = Self::send_chunk(request).await?;
        ensure!(
            updated.id == asset.id
                && updated.item_id == asset.item_id
                && updated.size_bytes == asset.size_bytes
                && updated.uploaded_bytes == expected
                && (updated.status == Status::Uploading) == (expected < asset.size_bytes),
            "the server returned inconsistent upload progress"
        );
        Ok(updated)
    }

    fn request(&self, method: Method, path: &str) -> anyhow::Result<RequestBuilder> {
        Ok(self
            .client
            .request(method, self.base.join(path)?)
            .bearer_auth(&self.token))
    }

    async fn send<T: DeserializeOwned>(
        request: RequestBuilder,
        operation: &str,
    ) -> anyhow::Result<T> {
        let response = Self::response(request, operation).await?;
        Self::decode(response, operation).await
    }

    async fn send_chunk(request: RequestBuilder) -> anyhow::Result<Asset> {
        let mut delays = UPLOAD_RETRY_DELAYS_MS.into_iter();
        loop {
            let attempt = request
                .try_clone()
                .context("could not retry upload chunk")?;
            let response = Self::response(attempt, "upload chunk").await?;
            if response.status() != StatusCode::SERVICE_UNAVAILABLE {
                return Self::decode(response, "upload chunk").await;
            }
            let error: serde_json::Value = response.json().await.unwrap_or_default();
            let delay = delays
                .next()
                .filter(|_| error["error"]["code"] == "upload_busy");
            let Some(delay) = delay else {
                anyhow::bail!("upload chunk returned HTTP 503");
            };
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }

    async fn response(request: RequestBuilder, operation: &str) -> anyhow::Result<Response> {
        request
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| operation.to_owned())
    }

    async fn expect_no_content(request: RequestBuilder, operation: &str) -> anyhow::Result<()> {
        let response = Self::response(request, operation).await?;
        ensure!(
            response.status() == StatusCode::NO_CONTENT,
            "{operation} returned HTTP {}",
            response.status().as_u16()
        );
        Ok(())
    }

    async fn decode<T: DeserializeOwned>(response: Response, operation: &str) -> anyhow::Result<T> {
        ensure!(
            response.status().is_success(),
            "{operation} returned HTTP {}",
            response.status().as_u16()
        );
        response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| operation.to_owned())
    }
}
