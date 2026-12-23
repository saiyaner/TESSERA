//! Minimal, zero-bloat AWS Signature V4 streaming S3 client for MinIO S3.
//!
//! Supports Multipart Upload (`Create`, Presigned `UploadPart`, `Complete`, `Abort`),
//! O(1)-RAM streaming `GetObject` SHA-256 verification, `PutObject`, `DeleteObject`,
//! and `CreateBucket` (with optional Object Lock for WORM archival).

use crate::error::AppError;
use chrono::Utc;
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, HOST};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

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

    pub fn from_env() -> Result<Self, AppError> {
        let endpoint = std::env::var("MINIO_ENDPOINT")
            .unwrap_or_else(|_| "http://127.0.0.1:9000".into());
        let access_key = std::env::var("MINIO_ACCESS_KEY")
            .unwrap_or_else(|_| "tessera_minio_admin".into());
        let secret_key = std::env::var("MINIO_SECRET_KEY")
            .unwrap_or_else(|_| "change_me_minio_secret_key".into());
        Self::new(endpoint, access_key, secret_key, S3Buckets::default())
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
        let k_date = Self::hmac_sha256(format!("AWS4{}", self.secret_key).as_bytes(), date_stamp.as_bytes());
        let k_region = Self::hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = Self::hmac_sha256(&k_region, b"s3");
        Self::hmac_sha256(&k_service, b"aws4_request")
    }

    /// Signs an S3 HTTP request using AWS Signature V4 (`UNSIGNED-PAYLOAD` or exact SHA-256).
    fn sign_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        canonical_query: &str,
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

    /// Creates a bucket if it does not exist (`object_lock = true` enables WORM mode on MinIO).
    pub async fn ensure_bucket(&self, bucket: &str, object_lock: bool) -> Result<(), AppError> {
        let uri = format!("/{}", Self::uri_encode(bucket, true));
        let empty_hash = hex::encode(Sha256::digest(b""));
        let mut extra = Vec::new();
        if object_lock {
            extra.push(("x-amz-bucket-object-lock-enabled", "true"));
        }
        let headers = self.sign_headers("PUT", &uri, "", &empty_hash, &extra);
        let resp = self
            .http
            .put(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 ensure_bucket: {e}")))?;

        let status = resp.status().as_u16();
        if status == 200 || status == 204 || status == 409 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(AppError::Internal(format!(
            "s3 ensure_bucket '{bucket}' failed ({status}): {body}"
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
        let headers = self.sign_headers("POST", &uri, query, &empty_hash, &[]);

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
    ) -> String {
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

        let mut params = vec![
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
        let sig = hex::encode(Self::hmac_sha256(
            &self.signing_key(&date_stamp),
            string_to_sign.as_bytes(),
        ));

        format!(
            "{}{}?{}&X-Amz-Signature={}",
            self.endpoint, uri, canonical_query, sig
        )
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
        let headers = self.sign_headers("PUT", &uri, &query, &payload_hash, &[]);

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
        );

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
        let headers = self.sign_headers("DELETE", &uri, &query, &empty_hash, &[]);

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
    pub async fn stream_object_sha256_and_size(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<(u64, String), AppError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("GET", &uri, "", &empty_hash, &[]);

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

        let mut hasher = Sha256::new();
        let mut total_bytes: u64 = 0;
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res
                .map_err(|e| AppError::Internal(format!("s3 stream chunk error: {e}")))?;
            total_bytes = total_bytes.saturating_add(chunk.len() as u64);
            hasher.update(&chunk);
        }

        Ok((total_bytes, hex::encode(hasher.finalize())))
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
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_str(content_type).unwrap());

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

    /// Deletes an object from MinIO S3 (used when streaming SHA-256 verification fails).
    pub async fn delete_object(&self, bucket: &str, key: &str) -> Result<(), AppError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("DELETE", &uri, "", &empty_hash, &[]);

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
        let headers = self.sign_headers("GET", &uri, "", &empty_hash, &[]);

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

    /// Checks whether an object exists in MinIO (`HEAD /{bucket}/{key}`).
    pub async fn head_object_exists(&self, bucket: &str, key: &str) -> Result<bool, AppError> {
        let uri = format!(
            "/{}/{}",
            Self::uri_encode(bucket, true),
            Self::uri_encode(key, false)
        );
        let empty_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("HEAD", &uri, "", &empty_hash, &[]);

        let resp = self
            .http
            .head(format!("{}{}", self.endpoint, uri))
            .headers(headers)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 head_object: {e}")))?;

        Ok(resp.status().is_success())
    }
}
