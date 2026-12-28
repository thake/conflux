use super::*;
use axum::body::Bytes;

pub(super) struct MockPresentationState {
    pub(super) presentation_id: String,
    pub(super) presentation_name: String,
    pub(super) current_page: u32,
    pub(super) total_pages: u32,
    /// `uploadTemporaryId` -> `(uploadToken, filename)`
    pub(super) upload_tokens: HashMap<String, (String, String)>,
    pub(super) uploaded_presentations: Vec<(String, usize)>,
}

impl Default for MockPresentationState {
    fn default() -> Self {
        Self {
            presentation_id: "pres-q4".to_string(),
            presentation_name: "Architecture Slides.pdf".to_string(),
            current_page: 1,
            total_pages: 5,
            upload_tokens: HashMap::new(),
            uploaded_presentations: Vec::new(),
        }
    }
}

impl MockPresentationState {
    pub(super) fn current_page_json(&self) -> Value {
        json!({
            "pageId": format!("{}/{}", self.presentation_id, self.current_page),
            "presentationId": self.presentation_id,
            "presentationName": self.presentation_name,
            "num": self.current_page,
            "totalPages": self.total_pages,
            "svgUrl": format!("/slides/{}.svg", self.current_page),
            "width": 1280.0,
            "height": 720.0
        })
    }
}

pub(super) async fn try_handle_presentation_op(
    id: &str,
    query: &str,
    vars: &Value,
    state: &Arc<RwLock<MockRoomState>>,
) -> Option<Value> {
    if query.contains("pres_page(") {
        let num = vars.get("num").and_then(Value::as_u64).unwrap_or(1) as u32;
        let s = state.read().await;
        let pres = &s.presentation;
        let rows = if num >= 1 && num <= pres.total_pages {
            vec![json!({
                "pageId": format!("{}/{}", pres.presentation_id, num),
                "num": num,
            })]
        } else {
            Vec::new()
        };
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "pres_page": rows } }
        }));
    }

    if query.contains("presentationSetPage") {
        let page_id = vars.get("pageId").and_then(Value::as_str).unwrap_or("");
        let target_num = page_id
            .rsplit('/')
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(1);
        let mut s = state.write().await;
        if target_num >= 1 && target_num <= s.presentation.total_pages {
            s.presentation.current_page = target_num;
            let _ = s.change_tx.send(());
        }
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "presentationSetPage": true } }
        }));
    }

    if query.contains("presentationRequestUploadToken") {
        let temp_id = vars
            .get("uploadTemporaryId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let filename = vars
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or("uploaded.pdf")
            .to_string();
        let token = format!("tok-{}", Uuid::new_v4().simple());
        state
            .write()
            .await
            .presentation
            .upload_tokens
            .insert(temp_id, (token, filename));
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "presentationRequestUploadToken": true } }
        }));
    }

    if query.contains("pres_presentation_uploadToken") {
        let temp_id = vars
            .get("uploadTemporaryId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let s = state.read().await;
        let rows = if let Some((tok, _)) = s.presentation.upload_tokens.get(temp_id) {
            vec![json!({
                "uploadToken": tok,
                "presentationId": format!("pres-up-{}", &tok[..tok.len().min(10)]),
            })]
        } else {
            Vec::new()
        };
        return Some(json!({
            "id": id,
            "type": "next",
            "payload": { "data": { "pres_presentation_uploadToken": rows } }
        }));
    }

    None
}

pub(super) async fn handle_presentation_upload(
    Path(token): Path<String>,
    State(state): State<Arc<RwLock<MockRoomState>>>,
    body: Bytes,
) -> impl IntoResponse {
    let mut s = state.write().await;
    let matched = s
        .presentation
        .upload_tokens
        .iter()
        .find(|(_, (tok, _))| tok == &token)
        .map(|(k, (_, name))| (k.clone(), name.clone()));
    let Some((temp_key, filename)) = matched else {
        return (axum::http::StatusCode::FORBIDDEN, "Invalid upload token").into_response();
    };
    if body.is_empty() {
        return (axum::http::StatusCode::BAD_REQUEST, "Empty upload body").into_response();
    }
    s.presentation.upload_tokens.remove(&temp_key);
    s.presentation
        .uploaded_presentations
        .push((filename.clone(), body.len()));
    s.presentation.presentation_id =
        format!("pres-up-{}", s.presentation.uploaded_presentations.len());
    s.presentation.presentation_name = filename;
    s.presentation.current_page = 1;
    s.presentation.total_pages = 3;
    let _ = s.change_tx.send(());
    (axum::http::StatusCode::OK, "OK").into_response()
}

pub(super) async fn serve_numbered_slide_svg(Path(num_svg): Path<String>) -> impl IntoResponse {
    let num = num_svg.trim_end_matches(".svg");
    if num == "1" {
        const SLIDE_1_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="720" viewBox="0 0 1280 720">
  <rect width="1280" height="720" fill="#f8fafc"/>
  <rect x="0" y="0" width="1280" height="92" fill="#1e293b"/>
  <text x="48" y="58" font-family="Sans" font-size="34" font-weight="bold" fill="#f8fafc">Conflux — Multi-Protocol Architecture</text>
  <rect x="64" y="140" width="520" height="480" rx="14" fill="#ffffff" stroke="#cbd5e1" stroke-width="2"/>
  <text x="96" y="196" font-family="Sans" font-size="26" font-weight="bold" fill="#0f172a">Supported Backends</text>
  <text x="96" y="254" font-family="Sans" font-size="22" fill="#334155">• Skype for Business 2019 (UCWA + ICE + SRTP)</text>
  <text x="96" y="302" font-family="Sans" font-size="22" fill="#334155">• BigBlueButton 3.0+ (GraphQL WS + WebRTC)</text>
  <text x="96" y="350" font-family="Sans" font-size="22" fill="#334155">• Capability-driven Breakouts &amp; Whiteboard</text>
  <rect x="640" y="140" width="576" height="480" rx="14" fill="#ffffff" stroke="#cbd5e1" stroke-width="2"/>
  <text x="676" y="196" font-family="Sans" font-size="26" font-weight="bold" fill="#0f172a">Media Pipeline</text>
  <rect x="688" y="420" width="90" height="150" rx="6" fill="#3b82f6"/>
  <rect x="818" y="340" width="90" height="230" rx="6" fill="#10b981"/>
  <rect x="948" y="260" width="90" height="310" rx="6" fill="#8b5cf6"/>
  <rect x="1078" y="300" width="90" height="270" rx="6" fill="#f59e0b"/>
</svg>"##;
        return (
            [(header::CONTENT_TYPE, "image/svg+xml")],
            SLIDE_1_SVG.to_string(),
        );
    }
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="720" viewBox="0 0 1280 720">
  <rect width="1280" height="720" fill="#f8fafc"/>
  <rect x="48" y="48" width="1184" height="624" rx="16" fill="#ffffff" stroke="#cbd5e1" stroke-width="3"/>
  <text x="96" y="132" font-family="sans-serif" font-size="38" font-weight="bold" fill="#0f172a">BigBlueButton Slide {num}</text>
</svg>"##
    );
    ([(header::CONTENT_TYPE, "image/svg+xml")], svg)
}
