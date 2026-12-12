//! AWS Signature V4 S3 client for `asset-worker` (MinIO Raw, Derived Artifacts, & WORM buckets).

use crate::error::WorkerError;
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, HOST};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct WorkerS3Buckets {
    pub raw: String,
    pub artifacts: String,
    pub worm: String,
}

impl Default for WorkerS3Buckets {
    fn default() -> Self {
        Self {
            raw: std::env::var("MINIO_BUCKET_RAW")
                .unwrap_or_else(|_| "tessera-raw-assets".into()),
            artifacts: std::env::var("MINIO_BUCKET_ARTIFACTS")
                .unwrap_or_else(|_| "tessera-derived-artifacts".into()),
            worm: std::env::var("MINIO_BUCKET_WORM")
                .unwrap_or_else(|_| "tessera-audit-worm".into()),
        }
    }
}

#[derive(Clone)]
pub struct WorkerS3Client {
    endpoint: String,
    host_header: String,
    access_key: String,
    secret_key: String,
    region: String,
    http: reqwest::Client,
    pub buckets: WorkerS3Buckets,
}

impl WorkerS3Client {
    pub fn new(
        endpoint: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
        buckets: WorkerS3Buckets,
    ) -> Result<Self, WorkerError> {
        let ep = endpoint.into().trim_end_matches('/').to_string();
        let host_header = ep
            .strip_prefix("http://")
            .or_else(|| ep.strip_prefix("https://"))
            .unwrap_or(&ep)
            .to_string();
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| WorkerError::S3(format!("reqwest init: {e}")))?;

        Ok(Self {
            endpoint: ep,
            host_header,
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            region: "us-east-1".into(),
            http,
            buckets,
        })
    }

    pub fn from_env() -> Result<Self, WorkerError> {
        let endpoint = std::env::var("MINIO_ENDPOINT")
            .unwrap_or_else(|_| "http://127.0.0.1:9000".into());
        let access_key = std::env::var("MINIO_ACCESS_KEY")
            .unwrap_or_else(|_| "tessera_minio_admin".into());
        let secret_key = std::env::var("MINIO_SECRET_KEY")
            .unwrap_or_else(|_| "change_me_minio_secret_key".into());
        Self::new(endpoint, access_key, secret_key, WorkerS3Buckets::default())
    }

    fn uri_encode(input: &str, encode_slash: bool) -> String {
        let mut out = String::with_capacity(input.len());
        for b in input.bytes() {
            let unreserved = b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'_' | b'.' | b'~')
                || (!encode_slash && b == b'/');
            if unreserved {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{:02X}", b));
            }
        }
        out
    }

    fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC key");
        mac.update(msg);
        mac.finalize().into_bytes().to_vec()
    }

    fn signing_key(&self, date_stamp: &str) -> Vec<u8> {
        let k_date = Self::hmac_sha256(
            format!("AWS4{}", self.secret_key).as_bytes(),
            date_stamp.as_bytes(),
        );
        let k_region = Self::hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = Self::hmac_sha256(&k_region, b"s3");
        Self::hmac_sha256(&k_service, b"aws4_request")
    }

    fn sign_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        payload_sha256: &str,
        extra_headers: &[(&str, &str)],
    ) -> HeaderMap {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let mut hdrs: Vec<(String, String)> = vec![
            ("host".into(), self.host_header.clone()),
            ("x-amz-content-sha256".into(), payload_sha256.to_string()),
            ("x-amz-date".into(), amz_date.clone()),
        ];
        for (k, v) in extra_headers {
            hdrs.push((k.to_ascii_lowercase(), v.trim().to_string()));
        }
        hdrs.sort_by(|a, b| a.0.cmp(&b.0));

        let canonical_headers: String = hdrs.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let signed_headers: String = hdrs
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(";");

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{req_hash}");
        let sig = hex::encode(Self::hmac_sha256(
            &self.signing_key(&date_stamp),
            string_to_sign.as_bytes(),
        ));
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}",
            self.access_key
        );

        let mut map = HeaderMap::new();
        map.insert(HOST, HeaderValue::from_str(&self.host_header).unwrap());
        map.insert(
            HeaderName::from_static("x-amz-content-sha256"),
            HeaderValue::from_str(payload_sha256).unwrap(),
        );
        map.insert(
            HeaderName::from_static("x-amz-date"),
            HeaderValue::from_str(&amz_date).unwrap(),
        );
        map.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_str(&auth).unwrap(),
        );
        for (k, v) in extra_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                map.insert(hn, hv);
            }
        }
        map
    }

    pub async fn ensure_bucket(&self, bucket: &str, object_lock: bool) -> Result<(), WorkerError> {
        let uri = format!("/{}", Self::uri_encode(bucket, true));
        let empty_hash = hex::encode(Sha256::digest(b""));
        let mut extra = Vec::new();
        if object_lock {
            extra.push(("x-amz-bucket-object-lock-enabled", "true"));
        }
        let headers = self.sign_headers("PUT", &uri, &empty_hash, &extra);
        let resp = self
            .http
            .put(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("ensure_bucket: {e}")))?;

        let status = resp.status().as_u16();
        if status == 200 || status == 204 || status == 409 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(WorkerError::S3(format!(
            "ensure_bucket '{bucket}' failed ({status}): {body}"
        )))
    }

    pub async fn get_object_bytes(&self, bucket: &str, key: &str) -> Result<Vec<u8>, WorkerError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("GET", &uri, &empty_hash, &[]);

        let resp = self
            .http
            .get(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("get_object: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(WorkerError::S3(format!(
                "get_object '{bucket}/{key}' failed ({status}): {body}"
            )));
        }
        resp.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| WorkerError::S3(format!("read object body: {e}")))
    }

    pub async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<Option<String>, WorkerError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let payload_hash = hex::encode(Sha256::digest(&bytes));
        let mut headers = self.sign_headers(
            "PUT",
            &uri,
            &payload_hash,
            &[("content-type", content_type)],
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_str(content_type).unwrap());

        let resp = self
            .http
            .put(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .body(bytes)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("put_object: {e}")))?;

        let status = resp.status();
        let version_id = resp
            .headers()
            .get("x-amz-version-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(WorkerError::S3(format!(
                "put_object '{bucket}/{key}' failed ({status}): {body}"
            )));
        }
        Ok(version_id)
    }

    pub async fn head_object_exists(&self, bucket: &str, key: &str) -> Result<bool, WorkerError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("HEAD", &uri, &empty_hash, &[]);

        let resp = self
            .http
            .head(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("head_object: {e}")))?;

        Ok(resp.status().is_success())
    }
}
