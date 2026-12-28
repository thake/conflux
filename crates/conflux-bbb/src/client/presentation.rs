//! BigBlueButton 3.0 & 4.0 presentation slide navigation and file upload.
//!
//! Pure-core helpers build RFC 7578 `multipart/form-data` payloads and parse GraphQL
//! responses; the imperative methods on [`BbbClient`] run `presentationSetPage` and the
//! official 3-step upload flow (`presentationRequestUploadToken` ->
//! `pres_presentation_uploadToken` -> `POST /bigbluebutton/presentation/{token}/upload`).

use super::*;

/// Maximum presentation upload size matching BBB's default `uploadSizeMax` (30 MiB).
pub const MAX_PRESENTATION_UPLOAD_BYTES: usize = 30 * 1024 * 1024;

/// Sanitizes an arbitrary filename into a safe single-component basename for BBB GraphQL
/// and HTTP `Content-Disposition` headers (strips path separators, CR/LF, quotes, control chars).
pub fn sanitize_presentation_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\'' && *c != ';')
        .take(180)
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        "presentation.pdf".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Maps a presentation filename extension to BBB's accepted MIME type, or returns an error
/// for unsupported file extensions.
pub fn infer_presentation_mime(filename: &str) -> Result<&'static str> {
    let ext = filename
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => Ok("application/pdf"),
        "png" => Ok("image/png"),
        "jpg" | "jpeg" => Ok("image/jpeg"),
        "webp" => Ok("image/webp"),
        "svg" => Ok("image/svg+xml"),
        "ppt" => Ok("application/vnd.ms-powerpoint"),
        "pptx" => Ok("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "doc" => Ok("application/msword"),
        "docx" => Ok("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "xls" => Ok("application/vnd.ms-excel"),
        "xlsx" => Ok("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "odp" => Ok("application/vnd.oasis.opendocument.presentation"),
        "odt" => Ok("application/vnd.oasis.opendocument.text"),
        "ods" => Ok("application/vnd.oasis.opendocument.spreadsheet"),
        "txt" => Ok("text/plain"),
        "rtf" => Ok("application/rtf"),
        _ => Err(BbbError::Presentation(format!(
            "Unsupported presentation file type '.{ext}' (supported: PDF, PNG, JPEG, WebP, PPTX, ODP, DOCX)"
        ))),
    }
}

/// Validates that a server-returned `uploadToken` is a safe single URL path segment.
pub fn is_safe_upload_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 256
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !token.contains("..")
}

/// Pure-core RFC 7578 `multipart/form-data` builder matching BBB 3.0/4.0 HTML5 client's
/// `presentation-uploader` `FormData` fields (`fileUpload`, `conference`, `room`,
/// `temporaryPresentationId`, `pod_id`, `is_downloadable`, `current`).
pub fn build_presentation_multipart_body(
    boundary: &str,
    meeting_id: &str,
    temp_pres_id: &str,
    filename: &str,
    mime: &str,
    file_bytes: &[u8],
) -> Vec<u8> {
    let safe_name = sanitize_presentation_filename(filename);
    let mut body = Vec::with_capacity(file_bytes.len() + 1024);

    let push_text = |buf: &mut Vec<u8>, name: &str, value: &str| {
        buf.extend_from_slice(b"--");
        buf.extend_from_slice(boundary.as_bytes());
        buf.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(b"\"\r\n\r\n");
        buf.extend_from_slice(value.as_bytes());
        buf.extend_from_slice(b"\r\n");
    };

    // File part first, matching BBB HTML5 client's FormData field order
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"fileUpload\"; filename=\"");
    body.extend_from_slice(safe_name.as_bytes());
    body.extend_from_slice(b"\"\r\nContent-Type: ");
    body.extend_from_slice(mime.as_bytes());
    body.extend_from_slice(b"\r\n\r\n");
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(b"\r\n");

    push_text(&mut body, "conference", meeting_id);
    push_text(&mut body, "room", meeting_id);
    push_text(&mut body, "temporaryPresentationId", temp_pres_id);
    push_text(&mut body, "pod_id", "DEFAULT_PRESENTATION_POD");
    push_text(&mut body, "is_downloadable", "false");
    push_text(&mut body, "current", "true");

    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    body
}

/// Extracts `uploadToken` from a `pres_presentation_uploadToken` GraphQL query response.
pub fn extract_upload_token(resp: &Value) -> Option<String> {
    resp.pointer("/data/pres_presentation_uploadToken/0/uploadToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extracts `pageId` for `target_num` from a `pres_page` GraphQL query response.
pub fn extract_page_id_for_num(resp: &Value, target_num: u32) -> Option<String> {
    let rows = resp.pointer("/data/pres_page")?.as_array()?;
    rows.iter()
        .find(|row| row.get("num").and_then(Value::as_u64) == Some(u64::from(target_num)))
        .or_else(|| rows.first())
        .and_then(|row| row.get("pageId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl BbbClient {
    /// Presenter action: switches the active presentation to 1-based slide `page_num`
    /// (`pres_page` query → `presentationSetPage` GraphQL mutation).
    pub async fn set_presentation_page(&self, page_num: u32) -> Result<()> {
        if page_num == 0 {
            return Err(BbbError::Presentation(
                "Slide page number must be >= 1".into(),
            ));
        }
        self.ensure_presenter_if_moderator().await;
        let (pres_id, total_pages) = {
            let s = self.shared.read().await;
            let sl = s
                .current_slide
                .as_ref()
                .ok_or_else(|| BbbError::GraphQl("No active presentation to navigate".into()))?;
            (sl.presentation_id.clone(), sl.total_pages)
        };
        if total_pages > 0 && page_num > total_pages {
            return Err(BbbError::Presentation(format!(
                "Slide {page_num} exceeds total pages ({total_pages})"
            )));
        }

        let resp = self
            .execute_mutation(
                "query GetPresentationPage($presentationId: String!, $num: Int!) { pres_page(where: { presentationId: { _eq: $presentationId }, num: { _eq: $num } }, limit: 1) { pageId num } }",
                json!({
                    "presentationId": pres_id,
                    "num": page_num,
                }),
            )
            .await?;
        let page_id = extract_page_id_for_num(&resp, page_num).ok_or_else(|| {
            BbbError::GraphQl(format!(
                "Presentation page {page_num} not found on server (presenter role required)"
            ))
        })?;

        self.execute_mutation(
            "mutation PresentationSetPage($presentationId: String!, $pageId: String!) { presentationSetPage(presentationId: $presentationId, pageId: $pageId) }",
            json!({
                "presentationId": pres_id,
                "pageId": page_id,
            }),
        )
        .await?;
        Ok(())
    }

    /// Presenter action: uploads a PDF/image/Office presentation deck to BBB 3.0/4.0 via
    /// `presentationRequestUploadToken` + `pres_presentation_uploadToken` +
    /// `POST /bigbluebutton/presentation/{uploadToken}/upload`.
    pub async fn upload_presentation(&self, filename: &str, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Err(BbbError::Presentation("Presentation file is empty".into()));
        }
        if bytes.len() > MAX_PRESENTATION_UPLOAD_BYTES {
            return Err(BbbError::Presentation(format!(
                "Presentation file exceeds the {} MiB upload limit",
                MAX_PRESENTATION_UPLOAD_BYTES / (1024 * 1024)
            )));
        }
        let safe_name = sanitize_presentation_filename(filename);
        let mime = infer_presentation_mime(&safe_name)?;

        self.ensure_presenter_if_moderator().await;
        let (origin, meeting_id) = {
            let s = self.shared.read().await;
            let origin = s.origin.clone();
            let mid = s.meeting_id.clone().ok_or_else(|| {
                BbbError::GraphQl("Meeting ID not yet available for presentation upload".into())
            })?;
            (origin, mid)
        };
        if origin.is_empty() {
            return Err(BbbError::NotConnected);
        }

        let temp_id = format!("conflux-pres-{}", Uuid::new_v4());
        self.execute_mutation(
            "mutation PresentationRequestUploadToken($podId: String!, $filename: String!, $uploadTemporaryId: String!) { presentationRequestUploadToken(podId: $podId, filename: $filename, uploadTemporaryId: $uploadTemporaryId) }",
            json!({
                "podId": "DEFAULT_PRESENTATION_POD",
                "filename": safe_name,
                "uploadTemporaryId": temp_id,
            }),
        )
        .await?;

        let mut upload_token: Option<String> = None;
        for attempt in 0..20 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            if let Ok(resp) = self
                .execute_mutation(
                    "query GetPresentationUploadToken($uploadTemporaryId: String!) { pres_presentation_uploadToken(where: { uploadTemporaryId: { _eq: $uploadTemporaryId } }) { uploadToken presentationId } }",
                    json!({ "uploadTemporaryId": temp_id }),
                )
                .await
                && let Some(tok) = extract_upload_token(&resp)
            {
                upload_token = Some(tok);
                break;
            }
        }
        let upload_token = upload_token.ok_or_else(|| {
            BbbError::GraphQl(
                "Timed out waiting for BBB presentation upload token (presenter role required)"
                    .into(),
            )
        })?;
        if !is_safe_upload_token(&upload_token) {
            return Err(BbbError::Presentation(
                "Server returned an invalid presentation upload token".into(),
            ));
        }

        let upload_url = format!(
            "{}/bigbluebutton/presentation/{upload_token}/upload",
            origin.trim_end_matches('/')
        );
        if !conflux_common::is_same_origin(&origin, &upload_url) {
            return Err(BbbError::Presentation(
                "Refusing cross-origin presentation upload URL".into(),
            ));
        }

        let boundary = format!("----ConfluxBbbUpload{}", Uuid::new_v4().simple());
        let body = build_presentation_multipart_body(
            &boundary,
            &meeting_id,
            &temp_id,
            &safe_name,
            mime,
            bytes,
        );
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let referer = format!("{}/html5client/", origin.trim_end_matches('/'));

        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            self.http
                .post(&upload_url)
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .header("Referer", &referer)
                .header("Sec-Fetch-Site", "same-origin")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Dest", "empty")
                .body(body)
                .send(),
        )
        .await
        .map_err(|_| BbbError::Presentation("Presentation upload timed out".into()))?
        .map_err(|e| {
            BbbError::Presentation(format!("Presentation upload failed: {}", e.without_url()))
        })?;

        if !resp.status().is_success() {
            return Err(BbbError::Presentation(format!(
                "Presentation upload rejected by server (HTTP {})",
                resp.status().as_u16()
            )));
        }

        info!(
            filename = %safe_name,
            bytes = bytes.len(),
            "Uploaded presentation to BigBlueButton (awaiting slide conversion)"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_and_mime_inference_guard_filenames_and_extensions() {
        assert_eq!(
            sanitize_presentation_filename("/home/user/Q4 \"Deck\";\r\n.pdf"),
            "Q4 Deck.pdf"
        );
        assert_eq!(sanitize_presentation_filename("..."), "presentation.pdf");
        assert_eq!(
            infer_presentation_mime("slides.PDF").unwrap(),
            "application/pdf"
        );
        assert_eq!(infer_presentation_mime("diagram.png").unwrap(), "image/png");
        assert_eq!(
            infer_presentation_mime("talk.pptx").unwrap(),
            "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        );
        assert!(infer_presentation_mime("malware.exe").is_err());
        assert!(is_safe_upload_token("tok_abc-123.45"));
        assert!(!is_safe_upload_token("../evil"));
        assert!(!is_safe_upload_token("tok/slash"));
    }

    #[test]
    fn multipart_body_contains_exact_bbb_form_fields_and_payload() {
        let body = build_presentation_multipart_body(
            "----Boundary123",
            "meet-42",
            "tmp-7",
            "/tmp/Roadmap.pdf",
            "application/pdf",
            b"%PDF-1.4\nhello",
        );
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"fileUpload\"; filename=\"Roadmap.pdf\""));
        assert!(text.contains("Content-Type: application/pdf"));
        assert!(text.contains("%PDF-1.4\nhello"));
        assert!(text.contains("name=\"conference\"\r\n\r\nmeet-42"));
        assert!(text.contains("name=\"room\"\r\n\r\nmeet-42"));
        assert!(text.contains("name=\"temporaryPresentationId\"\r\n\r\ntmp-7"));
        assert!(text.contains("name=\"pod_id\"\r\n\r\nDEFAULT_PRESENTATION_POD"));
        assert!(text.contains("name=\"is_downloadable\"\r\n\r\nfalse"));
        assert!(text.contains("name=\"current\"\r\n\r\ntrue"));
        assert!(text.ends_with("------Boundary123--\r\n"));
    }

    #[test]
    fn graphql_extractors_parse_upload_token_and_page_id() {
        let tok_resp = json!({
            "data": {
                "pres_presentation_uploadToken": [
                    { "uploadToken": "utok-999", "presentationId": "pres-new" }
                ]
            }
        });
        assert_eq!(extract_upload_token(&tok_resp).as_deref(), Some("utok-999"));

        let page_resp = json!({
            "data": {
                "pres_page": [
                    { "pageId": "pres-q4/2", "num": 2 }
                ]
            }
        });
        assert_eq!(
            extract_page_id_for_num(&page_resp, 2).as_deref(),
            Some("pres-q4/2")
        );
    }
}
