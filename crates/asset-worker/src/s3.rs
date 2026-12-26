//! AWS Signature V4 S3 client for `asset-worker` (MinIO Raw, Derived Artifacts, & WORM buckets).

use crate::error::WorkerError;
use base64::Engine as _;
use chrono::{SecondsFormat, Utc};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE, HOST,
};
use sha2::{Digest, Sha256};
use std::time::Duration;

type HmacSha256 = Hmac<Sha256>;

/// Local-development fallbacks for MinIO (never accepted in production).
pub const DEV_DEFAULT_MINIO_ENDPOINT: &str = "http://127.0.0.1:9000";
pub const DEV_DEFAULT_MINIO_ACCESS_KEY: &str = "tessera_minio_admin";
pub const DEV_DEFAULT_MINIO_SECRET_KEY: &str = "change_me_minio_secret_key";

/// Default COMPLIANCE retention applied to WORM bucket objects.
pub const WORM_DEFAULT_RETENTION_DAYS: i64 = 365;

/// Hard upper bound for any single S3 object downloaded into worker RAM (512 MiB).
pub const MAX_OBJECT_BYTES: usize = 512 * 1024 * 1024;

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
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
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

    /// Resolves S3 configuration from explicit values, failing closed in production
    /// when credentials are missing/empty or use insecure defaults (`AUDIT-P2-18`).
    pub fn from_env_values(
        is_prod: bool,
        endpoint: Option<String>,
        access_key: Option<String>,
        secret_key: Option<String>,
        buckets: WorkerS3Buckets,
    ) -> Result<Self, WorkerError> {
        let clean = |value: Option<String>| {
            value
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let endpoint = clean(endpoint);
        let access_key = clean(access_key);
        let secret_key = clean(secret_key);

        if is_prod {
            let endpoint = endpoint.ok_or_else(|| {
                WorkerError::Internal(
                    "MINIO_ENDPOINT must be explicitly set in production".into(),
                )
            })?;
            let access_key = access_key.ok_or_else(|| {
                WorkerError::Internal(
                    "MINIO_ACCESS_KEY must be explicitly set in production".into(),
                )
            })?;
            let secret_key = secret_key.ok_or_else(|| {
                WorkerError::Internal(
                    "MINIO_SECRET_KEY must be explicitly set in production".into(),
                )
            })?;
            if access_key == DEV_DEFAULT_MINIO_ACCESS_KEY
                || secret_key == DEV_DEFAULT_MINIO_SECRET_KEY
            {
                return Err(WorkerError::Internal(
                    "MINIO_ACCESS_KEY/MINIO_SECRET_KEY must not use insecure default values in production"
                        .into(),
                ));
            }
            return Self::new(endpoint, access_key, secret_key, buckets);
        }

        Self::new(
            endpoint.unwrap_or_else(|| DEV_DEFAULT_MINIO_ENDPOINT.to_string()),
            access_key.unwrap_or_else(|| DEV_DEFAULT_MINIO_ACCESS_KEY.to_string()),
            secret_key.unwrap_or_else(|| DEV_DEFAULT_MINIO_SECRET_KEY.to_string()),
            buckets,
        )
    }

    pub fn from_env() -> Result<Self, WorkerError> {
        Self::from_env_values(
            crate::reapers::is_production_env(),
            std::env::var("MINIO_ENDPOINT").ok(),
            std::env::var("MINIO_ACCESS_KEY").ok(),
            std::env::var("MINIO_SECRET_KEY").ok(),
            WorkerS3Buckets::default(),
        )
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

    fn hmac_sha256(key: &[u8], msg: &[u8]) -> Result<Vec<u8>, WorkerError> {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(key)
            .map_err(|_| WorkerError::Internal("invalid HMAC key length".into()))?;
        mac.update(msg);
        Ok(mac.finalize().into_bytes().to_vec())
    }

    fn signing_key(&self, date_stamp: &str) -> Result<Vec<u8>, WorkerError> {
        let k_date = Self::hmac_sha256(
            format!("AWS4{}", self.secret_key).as_bytes(),
            date_stamp.as_bytes(),
        )?;
        let k_region = Self::hmac_sha256(&k_date, self.region.as_bytes())?;
        let k_service = Self::hmac_sha256(&k_region, b"s3")?;
        Self::hmac_sha256(&k_service, b"aws4_request")
    }

    /// Self-contained RFC 1321 MD5 digest (required for S3 `Content-MD5` on WORM PUTs).
    fn md5_digest(data: &[u8]) -> [u8; 16] {
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
            0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
            0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
            0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
            0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
            0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
            0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
            0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
            0xeb86d391,
        ];
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14,
            20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11,
            16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];

        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while !(msg.len() + 8).is_multiple_of(64) {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_le_bytes());

        let mut a0: u32 = 0x67452301;
        let mut b0: u32 = 0xefcdab89;
        let mut c0: u32 = 0x98badcfe;
        let mut d0: u32 = 0x10325476;

        for chunk in msg.as_chunks::<64>().0 {
            let mut m = [0u32; 16];
            for (i, word) in m.iter_mut().enumerate() {
                *word = u32::from_le_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
            for i in 0..64 {
                let (f, g) = match i {
                    0..=15 => ((b & c) | (!b & d), i),
                    16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let temp = d;
                d = c;
                c = b;
                b = b.wrapping_add(
                    a.wrapping_add(f)
                        .wrapping_add(K[i])
                        .wrapping_add(m[g])
                        .rotate_left(S[i]),
                );
                a = temp;
            }
            a0 = a0.wrapping_add(a);
            b0 = b0.wrapping_add(b);
            c0 = c0.wrapping_add(c);
            d0 = d0.wrapping_add(d);
        }

        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&a0.to_le_bytes());
        out[4..8].copy_from_slice(&b0.to_le_bytes());
        out[8..12].copy_from_slice(&c0.to_le_bytes());
        out[12..16].copy_from_slice(&d0.to_le_bytes());
        out
    }

    /// Signs an S3 HTTP request using AWS Signature V4 with an explicit canonical query string.
    fn sign_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        canonical_query: &str,
        payload_sha256: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<HeaderMap, WorkerError> {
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

        let canonical_headers: String = hdrs
            .iter()
            .map(|(k, v)| format!("{k}:{v}\n"))
            .collect();
        let signed_headers: String = hdrs
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(";");

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));

        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{req_hash}");
        let signing_key = self.signing_key(&date_stamp)?;
        let sig = hex::encode(Self::hmac_sha256(
            &signing_key,
            string_to_sign.as_bytes(),
        )?);
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}",
            self.access_key
        );

        let mut map = HeaderMap::new();
        map.insert(
            HOST,
            HeaderValue::from_str(&self.host_header)
                .map_err(|e| WorkerError::S3(format!("invalid host header: {e}")))?,
        );
        map.insert(
            HeaderName::from_static("x-amz-content-sha256"),
            HeaderValue::from_str(payload_sha256)
                .map_err(|e| WorkerError::S3(format!("invalid payload sha256 header: {e}")))?,
        );
        map.insert(
            HeaderName::from_static("x-amz-date"),
            HeaderValue::from_str(&amz_date)
                .map_err(|e| WorkerError::S3(format!("invalid x-amz-date header: {e}")))?,
        );
        map.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_str(&auth)
                .map_err(|e| WorkerError::S3(format!("invalid authorization header: {e}")))?,
        );
        for (k, v) in extra_headers {
            let hn = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| WorkerError::S3(format!("invalid header name '{k}': {e}")))?;
            let hv = HeaderValue::from_str(v)
                .map_err(|e| WorkerError::S3(format!("invalid header value for '{k}': {e}")))?;
            map.insert(hn, hv);
        }
        Ok(map)
    }

    pub async fn ensure_bucket(&self, bucket: &str, object_lock: bool) -> Result<(), WorkerError> {
        let uri = format!("/{}", Self::uri_encode(bucket, true));
        let empty_hash = hex::encode(Sha256::digest(b""));
        let mut extra = Vec::new();
        if object_lock {
            extra.push(("x-amz-bucket-object-lock-enabled", "true"));
        }
        let headers = self.sign_headers("PUT", &uri, "", &empty_hash, &extra)?;
        let resp = self
            .http
            .put(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("ensure_bucket: {e}")))?;

        let status = resp.status().as_u16();
        if status != 200 && status != 204 && status != 409 {
            let body = resp.text().await.unwrap_or_default();
            return Err(WorkerError::S3(format!(
                "ensure_bucket '{bucket}' failed ({status}): {body}"
            )));
        }

        if object_lock {
            self.configure_worm_default_retention(bucket).await?;
        }
        Ok(())
    }

    /// Configures (or verifies) COMPLIANCE default Object Lock retention on a WORM bucket.
    /// Fails closed so a pre-existing non-locked bucket can never silently pass (`AUDIT-P1-20`).
    async fn configure_worm_default_retention(&self, bucket: &str) -> Result<(), WorkerError> {
        let uri = format!("/{}", Self::uri_encode(bucket, true));
        let query = "object-lock=";
        let xml = format!(
            "<ObjectLockConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
             <ObjectLockEnabled>Enabled</ObjectLockEnabled>\
             <Rule><DefaultRetention><Mode>COMPLIANCE</Mode><Days>{WORM_DEFAULT_RETENTION_DAYS}</Days>\
             </DefaultRetention></Rule></ObjectLockConfiguration>"
        );
        let payload_hash = hex::encode(Sha256::digest(xml.as_bytes()));
        let content_md5 =
            base64::engine::general_purpose::STANDARD.encode(Self::md5_digest(xml.as_bytes()));
        let headers = self.sign_headers(
            "PUT",
            &uri,
            query,
            &payload_hash,
            &[
                ("content-type", "application/xml"),
                ("content-md5", content_md5.as_str()),
            ],
        )?;
        let resp = self
            .http
            .put(format!("{}{}?object-lock", self.endpoint, uri))
            .headers(headers)
            .body(xml)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("configure object-lock: {e}")))?;

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(WorkerError::S3(format!(
            "bucket '{bucket}' does not have Object Lock / default COMPLIANCE retention configured ({status}): {body}"
        )))
    }

    /// Bounded streaming GET that aborts as soon as accumulated bytes exceed `max_bytes`.
    pub async fn get_object_bytes_bounded(
        &self,
        bucket: &str,
        key: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, WorkerError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("GET", &uri, "", &empty_hash, &[])?;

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

        if let Some(declared_len) = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
        {
            if declared_len > max_bytes {
                return Err(WorkerError::S3(format!(
                    "get_object '{bucket}/{key}' exceeds maximum allowed size: declared {declared_len} bytes > {max_bytes} bytes"
                )));
            }
        }

        let mut out = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res
                .map_err(|e| WorkerError::S3(format!("read object body: {e}")))?;
            let next_total = out.len().saturating_add(chunk.len());
            if next_total > max_bytes {
                return Err(WorkerError::S3(format!(
                    "get_object '{bucket}/{key}' exceeded maximum allowed size of {max_bytes} bytes"
                )));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    pub async fn get_object_bytes(&self, bucket: &str, key: &str) -> Result<Vec<u8>, WorkerError> {
        self.get_object_bytes_bounded(bucket, key, MAX_OBJECT_BYTES)
            .await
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
            "",
            &payload_hash,
            &[("content-type", content_type)],
        )?;
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(content_type)
                .map_err(|e| WorkerError::S3(format!("invalid content-type header: {e}")))?,
        );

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

    fn worm_retention_headers<'a>(
        content_type: &'a str,
        content_md5: &'a str,
        retain_until: &'a str,
    ) -> [(&'a str, &'a str); 4] {
        [
            ("content-type", content_type),
            ("content-md5", content_md5),
            ("x-amz-object-lock-mode", "COMPLIANCE"),
            ("x-amz-object-lock-retain-until-date", retain_until),
        ]
    }

    fn worm_retain_until(retain_days: i64) -> Result<String, WorkerError> {
        if retain_days <= 0 {
            return Err(WorkerError::Internal(format!(
                "invalid WORM retention period: retain_days must be positive (got {retain_days})"
            )));
        }
        let duration = chrono::Duration::try_days(retain_days).ok_or_else(|| {
            WorkerError::Internal(format!(
                "WORM retention period out of range: {retain_days} days"
            ))
        })?;
        let retain_until = Utc::now()
            .checked_add_signed(duration)
            .ok_or_else(|| {
                WorkerError::Internal(format!(
                    "WORM retention timestamp out of range: {retain_days} days"
                ))
            })?
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        Ok(retain_until)
    }

    /// Uploads an immutable WORM object with S3 Object Lock `COMPLIANCE` retention,
    /// `Content-MD5`, and an RFC 3339 UTC `x-amz-object-lock-retain-until-date` header.
    pub async fn put_object_with_worm_retention(
        &self,
        bucket: &str,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
        retain_days: i64,
    ) -> Result<Option<String>, WorkerError> {
        let retain_until = Self::worm_retain_until(retain_days)?;
        let content_md5 =
            base64::engine::general_purpose::STANDARD.encode(Self::md5_digest(&bytes));
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let payload_hash = hex::encode(Sha256::digest(&bytes));
        let extra =
            Self::worm_retention_headers(content_type, &content_md5, &retain_until);
        let mut headers = self.sign_headers("PUT", &uri, "", &payload_hash, &extra)?;
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(content_type)
                .map_err(|e| WorkerError::S3(format!("invalid content-type header: {e}")))?,
        );

        let resp = self
            .http
            .put(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .body(bytes)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("put_object_with_worm_retention: {e}")))?;

        let status = resp.status();
        let version_id = resp
            .headers()
            .get("x-amz-version-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(WorkerError::S3(format!(
                "put_object_with_worm_retention '{bucket}/{key}' failed ({status}): {body}"
            )));
        }
        Ok(version_id)
    }

    pub async fn delete_object(&self, bucket: &str, key: &str) -> Result<(), WorkerError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("DELETE", &uri, "", &empty_hash, &[])?;

        let resp = self
            .http
            .delete(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("delete_object: {e}")))?;

        let status = resp.status().as_u16();
        if status == 204 || status == 200 || status == 404 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(WorkerError::S3(format!(
            "delete_object '{bucket}/{key}' failed ({status}): {body}"
        )))
    }

    pub async fn abort_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> Result<(), WorkerError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let query = format!("uploadId={}", Self::uri_encode(upload_id, true));
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("DELETE", &uri, &query, &empty_hash, &[])?;

        let resp = self
            .http
            .delete(format!("{}{}?{}", self.endpoint, uri, query))
            .headers(headers)
            .send()
            .await
            .map_err(|e| WorkerError::S3(format!("abort_multipart_upload: {e}")))?;

        let status = resp.status().as_u16();
        if status == 204 || status == 200 || status == 404 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(WorkerError::S3(format!(
            "abort_multipart_upload '{bucket}/{key}' failed ({status}): {body}"
        )))
    }

    pub async fn head_object_exists(&self, bucket: &str, key: &str) -> Result<bool, WorkerError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("HEAD", &uri, "", &empty_hash, &[])?;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_buckets() -> WorkerS3Buckets {
        WorkerS3Buckets {
            raw: "raw".into(),
            artifacts: "artifacts".into(),
            worm: "worm".into(),
        }
    }

    fn md5_hex(data: &[u8]) -> String {
        WorkerS3Client::md5_digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn md5_digest_matches_rfc1321_test_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn worm_retain_until_is_rfc3339_utc_and_rejects_non_positive_days() {
        let ts = WorkerS3Client::worm_retain_until(7).unwrap();
        assert!(ts.ends_with('Z'), "retain-until must be UTC RFC3339: {ts}");
        assert!(chrono::DateTime::parse_from_rfc3339(&ts).is_ok());
        assert!(WorkerS3Client::worm_retain_until(0).is_err());
        assert!(WorkerS3Client::worm_retain_until(-1).is_err());
    }

    #[test]
    fn worm_retention_headers_use_compliance_mode_and_rfc3339_date() {
        let retain_until = WorkerS3Client::worm_retain_until(30).unwrap();
        let headers =
            WorkerS3Client::worm_retention_headers("application/json", "md5value", &retain_until);
        let lookup = |name: &str| {
            headers
                .iter()
                .find_map(|(k, v)| (*k == name).then_some(*v))
                .unwrap_or_else(|| panic!("missing header {name}"))
        };
        assert_eq!(lookup("content-type"), "application/json");
        assert_eq!(lookup("content-md5"), "md5value");
        assert_eq!(lookup("x-amz-object-lock-mode"), "COMPLIANCE");
        let retain = lookup("x-amz-object-lock-retain-until-date");
        assert!(retain.ends_with('Z'));
        assert!(chrono::DateTime::parse_from_rfc3339(retain).is_ok());
    }

    #[test]
    fn prod_s3_config_fails_closed_on_missing_or_default_credentials() {
        // Missing endpoint / credentials all fail in production.
        assert!(WorkerS3Client::from_env_values(
            true,
            None,
            Some("strong-access".into()),
            Some("strong-secret".into()),
            test_buckets(),
        )
        .is_err());
        assert!(WorkerS3Client::from_env_values(
            true,
            Some("https://s3.internal.example".into()),
            None,
            Some("strong-secret".into()),
            test_buckets(),
        )
        .is_err());
        assert!(WorkerS3Client::from_env_values(
            true,
            Some("https://s3.internal.example".into()),
            Some("strong-access".into()),
            None,
            test_buckets(),
        )
        .is_err());
        // Blank values fail closed too.
        assert!(WorkerS3Client::from_env_values(
            true,
            Some("   ".into()),
            Some("strong-access".into()),
            Some("strong-secret".into()),
            test_buckets(),
        )
        .is_err());

        // Weak MinIO dev defaults are rejected in production.
        assert!(WorkerS3Client::from_env_values(
            true,
            Some("https://s3.internal.example".into()),
            Some(DEV_DEFAULT_MINIO_ACCESS_KEY.into()),
            Some("strong-secret".into()),
            test_buckets(),
        )
        .is_err());
        assert!(WorkerS3Client::from_env_values(
            true,
            Some("https://s3.internal.example".into()),
            Some("strong-access".into()),
            Some(DEV_DEFAULT_MINIO_SECRET_KEY.into()),
            test_buckets(),
        )
        .is_err());

        // Strong production credentials are accepted.
        assert!(WorkerS3Client::from_env_values(
            true,
            Some("https://s3.internal.example".into()),
            Some("strong-access".into()),
            Some("strong-secret".into()),
            test_buckets(),
        )
        .is_ok());

        // Non-production still allows local defaults for developer ergonomics.
        assert!(WorkerS3Client::from_env_values(
            false,
            None,
            None,
            None,
            test_buckets(),
        )
        .is_ok());
    }

    #[test]
    fn sign_headers_returns_errors_instead_of_panicking_on_invalid_headers() {
        let bad_host = WorkerS3Client::new(
            "http://invalid\nhost",
            "access",
            "secret",
            test_buckets(),
        )
        .unwrap();
        let err = bad_host
            .sign_headers("GET", "/raw", "", "payloadhash", &[])
            .unwrap_err();
        assert!(matches!(err, WorkerError::S3(_)));

        let client = WorkerS3Client::new(
            "http://127.0.0.1:9000",
            "access",
            "secret",
            test_buckets(),
        )
        .unwrap();
        let err = client
            .sign_headers(
                "GET",
                "/raw",
                "",
                "payloadhash",
                &[("x-test", "bad\nvalue")],
            )
            .unwrap_err();
        assert!(matches!(err, WorkerError::S3(_)));

        let headers = client
            .sign_headers("GET", "/raw", "", "payloadhash", &[])
            .unwrap();
        assert!(headers.contains_key(HOST));
        assert!(headers.contains_key("authorization"));
    }
}
