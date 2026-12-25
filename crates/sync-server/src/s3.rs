//! Minimal, zero-bloat AWS Signature V4 streaming S3 client for MinIO S3.
//!
//! Supports Multipart Upload (`Create`, Presigned `UploadPart`, `Complete`, `Abort`),
//! O(1)-RAM streaming `GetObject` SHA-256 verification, `PutObject`, `DeleteObject`,
//! and `CreateBucket` (with optional Object Lock for WORM archival).

use crate::error::AppError;
use base64::Engine as _;
use chrono::{SecondsFormat, Utc};
use futures_util::{stream, Stream, StreamExt};
use hmac::{Hmac, Mac};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE, HOST,
};
use sha2::{Digest, Sha256};
use std::pin::Pin;
use std::time::Duration;

type HmacSha256 = Hmac<Sha256>;

/// Byte stream returned by [`S3Client::get_object_stream_bounded`].
pub type BoundedS3ObjectStream =
    Pin<Box<dyn Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static>>;

/// Local-development fallbacks for MinIO (never accepted in production).
pub const DEV_DEFAULT_MINIO_ENDPOINT: &str = "http://127.0.0.1:9000";
pub const DEV_DEFAULT_MINIO_ACCESS_KEY: &str = "tessera_minio_admin";
pub const DEV_DEFAULT_MINIO_SECRET_KEY: &str = "change_me_minio_secret_key";

/// Default COMPLIANCE retention applied to WORM bucket objects when no caller-supplied
/// retention is provided.
pub const WORM_DEFAULT_RETENTION_DAYS: i64 = 365;

#[derive(Debug, Clone)]
pub struct S3Buckets {
    pub raw: String,
    pub artifacts: String,
    pub worm: String,
}

impl Default for S3Buckets {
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
pub struct S3Client {
    endpoint: String,
    host_header: String,
    access_key: String,
    secret_key: String,
    region: String,
    http: reqwest::Client,
    pub buckets: S3Buckets,
}

impl S3Client {
    pub fn new(
        endpoint: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
        buckets: S3Buckets,
    ) -> Result<Self, AppError> {
        let ep = endpoint.into().trim_end_matches('/').to_string();
        let host_header = ep
            .strip_prefix("http://")
            .or_else(|| ep.strip_prefix("https://"))
            .unwrap_or(&ep)
            .to_string();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| AppError::Internal(format!("reqwest init: {e}")))?;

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
        buckets: S3Buckets,
    ) -> Result<Self, AppError> {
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
                AppError::Internal("MINIO_ENDPOINT must be explicitly set in production".into())
            })?;
            let access_key = access_key.ok_or_else(|| {
                AppError::Internal("MINIO_ACCESS_KEY must be explicitly set in production".into())
            })?;
            let secret_key = secret_key.ok_or_else(|| {
                AppError::Internal("MINIO_SECRET_KEY must be explicitly set in production".into())
            })?;
            if access_key == DEV_DEFAULT_MINIO_ACCESS_KEY
                || secret_key == DEV_DEFAULT_MINIO_SECRET_KEY
            {
                return Err(AppError::Internal(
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

    pub fn from_env() -> Result<Self, AppError> {
        Self::from_env_values(
            crate::auth::is_production_env(),
            std::env::var("MINIO_ENDPOINT").ok(),
            std::env::var("MINIO_ACCESS_KEY").ok(),
            std::env::var("MINIO_SECRET_KEY").ok(),
            S3Buckets::default(),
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

    fn hmac_sha256(key: &[u8], msg: &[u8]) -> Result<Vec<u8>, AppError> {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(key)
            .map_err(|e| AppError::Internal(format!("s3 hmac init: {e}")))?;
        mac.update(msg);
        Ok(mac.finalize().into_bytes().to_vec())
    }

    fn signing_key(&self, date_stamp: &str) -> Result<Vec<u8>, AppError> {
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
        while msg.len() % 64 != 56 {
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

    /// Signs an S3 HTTP request using AWS Signature V4 (`UNSIGNED-PAYLOAD` or exact SHA-256).
    fn sign_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        canonical_query: &str,
        payload_sha256: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<HeaderMap, AppError> {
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
                .map_err(|e| AppError::Internal(format!("invalid S3 host header: {e}")))?,
        );
        map.insert(
            HeaderName::from_static("x-amz-content-sha256"),
            HeaderValue::from_str(payload_sha256).map_err(|e| {
                AppError::Internal(format!("invalid S3 payload hash header: {e}"))
            })?,
        );
        map.insert(
            HeaderName::from_static("x-amz-date"),
            HeaderValue::from_str(&amz_date)
                .map_err(|e| AppError::Internal(format!("invalid S3 date header: {e}")))?,
        );
        map.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_str(&auth).map_err(|e| {
                AppError::Internal(format!("invalid S3 authorization header: {e}"))
            })?,
        );
        for (k, v) in extra_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                map.insert(hn, hv);
            }
        }
        Ok(map)
    }

    /// Creates a bucket if it does not exist (`object_lock = true` enables WORM mode on MinIO
    /// and configures COMPLIANCE default retention; an existing unlocked bucket fails loudly).
    pub async fn ensure_bucket(&self, bucket: &str, object_lock: bool) -> Result<(), AppError> {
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
            .map_err(|e| AppError::Internal(format!("s3 ensure_bucket: {e}")))?;

        let status = resp.status().as_u16();
        if status != 200 && status != 204 && status != 409 {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 ensure_bucket '{bucket}' failed ({status}): {body}"
            )));
        }

        if object_lock {
            self.configure_worm_default_retention(bucket).await?;
        }
        Ok(())
    }

    /// Configures (or verifies) COMPLIANCE default Object Lock retention on a WORM bucket.
    /// Fails closed so a pre-existing non-locked bucket can never silently pass (`AUDIT-P1-20`).
    async fn configure_worm_default_retention(&self, bucket: &str) -> Result<(), AppError> {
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
            .put(format!(
                "{}{}?object-lock",
                self.endpoint, uri
            ))
            .headers(headers)
            .body(xml)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 configure object-lock: {e}")))?;

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(AppError::Internal(format!(
            "s3 bucket '{bucket}' does not have Object Lock / default COMPLIANCE retention configured ({status}): {body}"
        )))
    }

    /// Initiates an S3 multipart upload and returns the `UploadId`.
    pub async fn create_multipart_upload(&self, bucket: &str, key: &str) -> Result<String, AppError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let query = "uploads=";
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("POST", &uri, query, &empty_hash, &[])?;

        let resp = self
            .http
            .post(format!("{}{}?uploads", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 create_multipart_upload: {e}")))?;

        let status = resp.status();
        let xml = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(AppError::Internal(format!(
                "s3 create_multipart_upload failed ({status}): {xml}"
            )));
        }

        let start = xml
            .find("<UploadId>")
            .map(|i| i + "<UploadId>".len())
            .ok_or_else(|| AppError::Internal(format!("missing <UploadId> in S3 response: {xml}")))?;
        let end = xml[start..]
            .find("</UploadId>")
            .map(|i| start + i)
            .ok_or_else(|| AppError::Internal(format!("missing </UploadId> in S3 response: {xml}")))?;
        Ok(xml[start..end].trim().to_string())
    }

    /// Generates an AWS SigV4 presigned `PUT` URL for uploading part `part_number`.
    pub fn presign_upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part_number: u32,
        expires_secs: u64,
    ) -> Result<String, AppError> {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let credential = format!("{}/{scope}", self.access_key);

        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );

        let mut params = [
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_string()),
            ("X-Amz-Credential", Self::uri_encode(&credential, true)),
            ("X-Amz-Date", amz_date.clone()),
            ("X-Amz-Expires", expires_secs.to_string()),
            ("X-Amz-SignedHeaders", "host".to_string()),
            ("partNumber", part_number.to_string()),
            ("uploadId", Self::uri_encode(upload_id, true)),
        ];
        params.sort_by(|a, b| a.0.cmp(b.0));

        let canonical_query: String = params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let canonical_request = format!(
            "PUT\n{uri}\n{canonical_query}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
            self.host_header
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{req_hash}");
        let signing_key = self.signing_key(&date_stamp)?;
        let sig = hex::encode(Self::hmac_sha256(
            &signing_key,
            string_to_sign.as_bytes(),
        )?);

        Ok(format!(
            "{}{}?{}&X-Amz-Signature={}",
            self.endpoint, uri, canonical_query, sig
        ))
    }

    /// Uploads a single multipart chunk directly (returns ETag).
    pub async fn upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part_number: u32,
        bytes: Vec<u8>,
    ) -> Result<String, AppError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let query = format!(
            "partNumber={}&uploadId={}",
            part_number,
            Self::uri_encode(upload_id, true)
        );
        let payload_hash = hex::encode(Sha256::digest(&bytes));
        let headers = self.sign_headers("PUT", &uri, &query, &payload_hash, &[])?;

        let resp = self
            .http
            .put(format!("{}{}?{}", self.endpoint, uri, query))
            .headers(headers)
            .body(bytes)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 upload_part: {e}")))?;

        let status = resp.status();
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .trim_matches('"')
            .to_string();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 upload_part failed ({status}): {body}"
            )));
        }
        Ok(etag)
    }

    /// Finalizes a multipart upload in MinIO S3.
    pub async fn complete_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<(), AppError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let query = format!("uploadId={}", Self::uri_encode(upload_id, true));

        let mut xml = String::from("<CompleteMultipartUpload>");
        for (num, etag) in parts {
            let clean_etag = etag.trim_matches('"');
            xml.push_str(&format!(
                "<Part><PartNumber>{num}</PartNumber><ETag>\"{clean_etag}\"</ETag></Part>"
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");

        let payload_hash = hex::encode(Sha256::digest(xml.as_bytes()));
        let headers = self.sign_headers(
            "POST",
            &uri,
            &query,
            &payload_hash,
            &[("content-type", "application/xml")],
        )?;

        let resp = self
            .http
            .post(format!("{}{}?{}", self.endpoint, uri, query))
            .headers(headers)
            .body(xml)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 complete_multipart_upload: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 complete_multipart_upload failed ({status}): {body}"
            )));
        }
        Ok(())
    }

    /// Aborts a multipart upload, freeing any orphaned part storage in MinIO.
    pub async fn abort_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> Result<(), AppError> {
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
            .map_err(|e| AppError::Internal(format!("s3 abort_multipart_upload: {e}")))?;

        let status = resp.status().as_u16();
        if status == 204 || status == 200 || status == 404 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(AppError::Internal(format!(
            "s3 abort_multipart_upload failed ({status}): {body}"
        )))
    }

    /// Opens a streaming `GET` against MinIO S3 and computes `(actual_size_bytes, full_object_sha256_hex)`
    /// in O(1) memory without relying on S3 multipart ETags or client-reported hashes (`AC-09`).
    /// Uses a bounded streaming cap (`AUDIT-P1-21`); kept for backwards compatibility.
    pub async fn stream_object_sha256_and_size(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<(u64, String), AppError> {
        let (sha256, size) = self
            .stream_object_sha256_and_size_bounded(bucket, key, u64::MAX)
            .await?;
        Ok((size, sha256))
    }

    /// Bounded streaming GET returning `(full_object_sha256_hex, actual_size_bytes)`.
    ///
    /// Aborts the stream immediately with `413 ERR_UPLOAD_SIZE_EXCEEDED` as soon as
    /// accumulated bytes exceed `max_allowed_bytes` so a lying `Content-Length`/declared
    /// size cannot force an unbounded download (`AUDIT-P1-21`).
    pub async fn stream_object_sha256_and_size_bounded(
        &self,
        bucket: &str,
        key: &str,
        max_allowed_bytes: u64,
    ) -> Result<(String, u64), AppError> {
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
            .map_err(|e| AppError::Internal(format!("s3 stream GET: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 stream GET failed ({status}): {body}"
            )));
        }

        if let Some(declared_len) = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            if declared_len > max_allowed_bytes {
                return Err(AppError::PayloadTooLarge {
                    code: "ERR_UPLOAD_SIZE_EXCEEDED",
                    message: format!(
                        "S3 object exceeds expected maximum size: declared {declared_len} bytes, max allowed {max_allowed_bytes} bytes"
                    ),
                });
            }
        }

        let mut hasher = Sha256::new();
        let mut total_bytes: u64 = 0;
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res
                .map_err(|e| AppError::Internal(format!("s3 stream chunk error: {e}")))?;
            let next_total = total_bytes.saturating_add(chunk.len() as u64);
            if next_total > max_allowed_bytes {
                return Err(AppError::PayloadTooLarge {
                    code: "ERR_UPLOAD_SIZE_EXCEEDED",
                    message: format!(
                        "S3 object exceeded expected maximum size: read > {max_allowed_bytes} bytes"
                    ),
                });
            }
            total_bytes = next_total;
            hasher.update(&chunk);
        }

        Ok((hex::encode(hasher.finalize()), total_bytes))
    }

    /// Issues a SigV4-signed `HEAD` request and returns the object's `Content-Length`
    /// so upload completion can reject declared-size lies before streaming (`AUDIT-P1-21`).
    pub async fn head_object_content_length(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<u64, AppError> {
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
            .map_err(|e| AppError::Internal(format!("s3 head_object_content_length: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            return Err(AppError::Internal(format!(
                "s3 head_object_content_length failed ({status})"
            )));
        }
        resp.headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| {
                AppError::Internal(
                    "s3 head_object_content_length response missing valid Content-Length".into(),
                )
            })
    }

    /// Uploads a single object to MinIO S3 (returns optional `x-amz-version-id`).
    pub async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<Option<String>, AppError> {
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
                .map_err(|e| AppError::Internal(format!("invalid content-type header: {e}")))?,
        );

        let resp = self
            .http
            .put(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .body(bytes)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 put_object: {e}")))?;

        let status = resp.status();
        let version_id = resp
            .headers()
            .get("x-amz-version-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 put_object failed ({status}): {body}"
            )));
        }
        Ok(version_id)
    }

    /// Uploads an immutable WORM object with S3 Object Lock `COMPLIANCE` retention.
    ///
    /// Sends `Content-MD5`, `x-amz-object-lock-mode: COMPLIANCE`, and an RFC 3339 UTC
    /// `x-amz-object-lock-retain-until-date` header as required by S3 Object Lock (`AUDIT-P1-20`).
    pub async fn put_object_with_worm_retention(
        &self,
        bucket: &str,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
        retain_days: i64,
    ) -> Result<Option<String>, AppError> {
        let retain_until = Self::worm_retain_until(retain_days)?;
        let content_md5 =
            base64::engine::general_purpose::STANDARD.encode(Self::md5_digest(&bytes));
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let payload_hash = hex::encode(Sha256::digest(&bytes));
        let extra = [
            ("content-type", content_type),
            ("content-md5", content_md5.as_str()),
            ("x-amz-object-lock-mode", "COMPLIANCE"),
            ("x-amz-object-lock-retain-until-date", retain_until.as_str()),
        ];
        let mut headers = self.sign_headers("PUT", &uri, "", &payload_hash, &extra)?;
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(content_type)
                .map_err(|e| AppError::Internal(format!("invalid content-type header: {e}")))?,
        );

        let resp = self
            .http
            .put(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .body(bytes)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 put_object_with_worm_retention: {e}")))?;

        let status = resp.status();
        let version_id = resp
            .headers()
            .get("x-amz-version-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 put_object_with_worm_retention failed ({status}): {body}"
            )));
        }
        Ok(version_id)
    }

    /// Deletes an object from MinIO S3 (used when streaming SHA-256 verification fails).
    pub async fn delete_object(&self, bucket: &str, key: &str) -> Result<(), AppError> {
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
            .map_err(|e| AppError::Internal(format!("s3 delete_object: {e}")))?;

        let status = resp.status().as_u16();
        if status == 204 || status == 200 || status == 404 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(AppError::Internal(format!(
            "s3 delete_object failed ({status}): {body}"
        )))
    }

    /// Reads an object's raw bytes from MinIO S3 (used by guest review asset streaming).
    pub async fn get_object_bytes(&self, bucket: &str, key: &str) -> Result<Vec<u8>, AppError> {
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
            .map_err(|e| AppError::Internal(format!("s3 get_object_bytes: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 get_object_bytes failed ({status}): {body}"
            )));
        }
        resp.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| AppError::Internal(format!("s3 get_object_bytes body: {e}")))
    }

    /// Opens a bounded streaming `GET` for anonymous/guest asset downloads.
    ///
    /// Rejects a declared `Content-Length` larger than `max_bytes` up front and
    /// returns a byte-counting stream that yields an error as soon as accumulated
    /// bytes exceed `max_bytes`, avoiding buffering the full object in memory.
    pub async fn get_object_stream_bounded(
        &self,
        bucket: &str,
        key: &str,
        max_bytes: usize,
    ) -> Result<(Option<u64>, BoundedS3ObjectStream), AppError> {
        let max_allowed = max_bytes as u64;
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
            .map_err(|e| AppError::Internal(format!("s3 get_object_stream_bounded: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 get_object_stream_bounded failed ({status}): {body}"
            )));
        }

        let declared_len = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        if let Some(len) = declared_len {
            if len > max_allowed {
                return Err(AppError::PayloadTooLarge {
                    code: "ERR_UPLOAD_SIZE_EXCEEDED",
                    message: format!(
                        "S3 object exceeds maximum allowed download size: declared {len} bytes, max allowed {max_allowed} bytes"
                    ),
                });
            }
        }

        let raw = Box::pin(resp.bytes_stream());
        let counted = stream::unfold(
            (raw, 0u64, false),
            move |(mut raw, total, exhausted)| async move {
                if exhausted {
                    return None;
                }
                let next_chunk = raw.next().await;
                match next_chunk {
                    None => None,
                    Some(Ok(chunk)) => {
                        let next_total = total.saturating_add(chunk.len() as u64);
                        if next_total > max_allowed {
                            return Some((
                                Err(std::io::Error::other(format!(
                                    "S3 object exceeded maximum allowed download size of {max_allowed} bytes"
                                ))),
                                (raw, next_total, true),
                            ));
                        }
                        Some((Ok(chunk.to_vec()), (raw, next_total, false)))
                    }
                    Some(Err(e)) => Some((
                        Err(std::io::Error::other(format!("s3 stream chunk error: {e}"))),
                        (raw, total, true),
                    )),
                }
            },
        );
        let stream: BoundedS3ObjectStream = Box::pin(counted);
        Ok((declared_len, stream))
    }

    /// Bounded object GET for anonymous/guest asset downloads.
    ///
    /// Rejects a declared `Content-Length` larger than `max_bytes` up front and
    /// otherwise streams at most `max_bytes + 1` bytes, aborting with
    /// `413 ERR_UPLOAD_SIZE_EXCEEDED` before buffering beyond `max_bytes`.
    pub async fn get_object_bytes_bounded(
        &self,
        bucket: &str,
        key: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, AppError> {
        let max_allowed = max_bytes as u64;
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
            .map_err(|e| AppError::Internal(format!("s3 get_object_bytes_bounded: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "s3 get_object_bytes_bounded failed ({status}): {body}"
            )));
        }

        let declared_len = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        if let Some(len) = declared_len {
            if len > max_allowed {
                return Err(AppError::PayloadTooLarge {
                    code: "ERR_UPLOAD_SIZE_EXCEEDED",
                    message: format!(
                        "S3 object exceeds maximum allowed download size: declared {len} bytes, max allowed {max_allowed} bytes"
                    ),
                });
            }
        }

        let initial_capacity = declared_len
            .map(|len| len.min(1024 * 1024) as usize)
            .unwrap_or(0);
        let mut out: Vec<u8> = Vec::with_capacity(initial_capacity);
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res
                .map_err(|e| AppError::Internal(format!("s3 get_object_bytes_bounded chunk: {e}")))?;
            let next_len = out
                .len()
                .checked_add(chunk.len())
                .ok_or_else(|| AppError::PayloadTooLarge {
                    code: "ERR_UPLOAD_SIZE_EXCEEDED",
                    message: format!(
                        "S3 object exceeds maximum allowed download size of {max_allowed} bytes"
                    ),
                })?;
            if next_len as u64 > max_allowed {
                return Err(AppError::PayloadTooLarge {
                    code: "ERR_UPLOAD_SIZE_EXCEEDED",
                    message: format!(
                        "S3 object exceeds maximum allowed download size of {max_allowed} bytes"
                    ),
                });
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// Checks whether an object exists in MinIO (`HEAD /{bucket}/{key}`).
    pub async fn head_object_exists(&self, bucket: &str, key: &str) -> Result<bool, AppError> {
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
            .map_err(|e| AppError::Internal(format!("s3 head_object: {e}")))?;

        Ok(resp.status().is_success())
    }

    /// Formats an Object Lock retain-until timestamp in RFC 3339 UTC.
    pub(crate) fn worm_retain_until(retain_days: i64) -> Result<String, AppError> {
        if retain_days <= 0 {
            return Err(AppError::Internal(format!(
                "invalid WORM retention period: retain_days must be positive (got {retain_days})"
            )));
        }
        let duration = chrono::Duration::try_days(retain_days).ok_or_else(|| {
            AppError::Internal(format!("WORM retention period out of range: {retain_days} days"))
        })?;
        let retain_until = Utc::now()
            .checked_add_signed(duration)
            .ok_or_else(|| {
                AppError::Internal(format!(
                    "WORM retention timestamp out of range: {retain_days} days"
                ))
            })?
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        Ok(retain_until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md5_hex(data: &[u8]) -> String {
        S3Client::md5_digest(data)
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
        let ts = S3Client::worm_retain_until(7).unwrap();
        assert!(ts.ends_with('Z'), "retain-until must be UTC RFC3339: {ts}");
        assert!(chrono::DateTime::parse_from_rfc3339(&ts).is_ok());
        assert!(S3Client::worm_retain_until(0).is_err());
        assert!(S3Client::worm_retain_until(-1).is_err());
    }
}
