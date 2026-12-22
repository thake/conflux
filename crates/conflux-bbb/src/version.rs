//! BigBlueButton version & media-bridge detection.
//!
//! Supports both BBB 3.0 (`bbb-webrtc-sfu` or single-room `user_current.livekit.livekitToken`)
//! and BBB 4.0+ (multi-room `user_current.livekitRooms` + LiveKit default), including production
//! clusters (such as Blindside Networks) that intentionally leave `<bbbVersion>` blank on
//! `/bigbluebutton/api` while still exposing `<graphqlWebsocketUrl>` and `<html5PluginSdkVersion>`.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Coarse BigBlueButton server generation used to choose compatible GraphQL queries & media bridges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BbbGeneration {
    /// BigBlueButton 4.0+ (`livekitRooms`, plugin SDK `>= 1.0`, LiveKit media).
    V4,
    /// BigBlueButton 3.0.x (GraphQL WebSocket, `bbb-webrtc-sfu` or single-room `livekit.livekitToken`).
    V3,
    /// Legacy BigBlueButton 2.x (Meteor/DDP — no GraphQL WebSocket endpoint).
    Legacy2x,
    /// Not yet determined (e.g., Greenlight frontend before redirect to a BBB node).
    #[default]
    Unknown,
}

/// Media bridge configured for a BigBlueButton meeting track class.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BbbMediaBridge {
    LiveKit,
    BbbWebrtcSfu,
    FullAudio,
    #[default]
    Unknown,
    Other(String),
}

impl BbbMediaBridge {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "livekit" => Self::LiveKit,
            "bbb-webrtc-sfu" | "sfu" | "sip" => Self::BbbWebrtcSfu,
            "fullaudio" => Self::FullAudio,
            "" => Self::Unknown,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::LiveKit => "livekit",
            Self::BbbWebrtcSfu => "bbb-webrtc-sfu",
            Self::FullAudio => "fullaudio",
            Self::Unknown => "unknown",
            Self::Other(s) => s.as_str(),
        }
    }
}

/// Active media bridges advertised by the BBB meeting (`meeting.*Bridge` or LiveKit JWT metadata).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BbbMediaBridges {
    pub audio: BbbMediaBridge,
    pub camera: BbbMediaBridge,
    pub screenshare: BbbMediaBridge,
}

impl BbbMediaBridges {
    pub fn livekit_all() -> Self {
        Self {
            audio: BbbMediaBridge::LiveKit,
            camera: BbbMediaBridge::LiveKit,
            screenshare: BbbMediaBridge::LiveKit,
        }
    }

    pub fn sfu_all() -> Self {
        Self {
            audio: BbbMediaBridge::BbbWebrtcSfu,
            camera: BbbMediaBridge::BbbWebrtcSfu,
            screenshare: BbbMediaBridge::BbbWebrtcSfu,
        }
    }

    pub fn uses_livekit(&self) -> bool {
        self.audio == BbbMediaBridge::LiveKit
            || self.camera == BbbMediaBridge::LiveKit
            || self.screenshare == BbbMediaBridge::LiveKit
    }

    pub fn uses_sfu(&self) -> bool {
        self.audio == BbbMediaBridge::BbbWebrtcSfu
            || self.camera == BbbMediaBridge::BbbWebrtcSfu
            || self.screenshare == BbbMediaBridge::BbbWebrtcSfu
    }

    /// Extracts BBB bridge metadata embedded inside a LiveKit room JWT (`metadata` claim).
    pub fn from_livekit_jwt(jwt: &str) -> Option<Self> {
        let payload_b64 = jwt.split('.').nth(1)?;
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
            .ok()?;
        let claims: Value = serde_json::from_slice(&decoded).ok()?;
        let meta_str = claims.get("metadata").and_then(Value::as_str)?;
        let meta: Value = serde_json::from_str(meta_str).ok()?;
        let audio = meta
            .get("bbb_audioBridge")
            .and_then(Value::as_str)
            .map(BbbMediaBridge::parse)
            .unwrap_or_default();
        let camera = meta
            .get("bbb_cameraBridge")
            .and_then(Value::as_str)
            .map(BbbMediaBridge::parse)
            .unwrap_or_default();
        let screenshare = meta
            .get("bbb_screenShareBridge")
            .and_then(Value::as_str)
            .map(BbbMediaBridge::parse)
            .unwrap_or_default();
        if audio == BbbMediaBridge::Unknown
            && camera == BbbMediaBridge::Unknown
            && screenshare == BbbMediaBridge::Unknown
        {
            return None;
        }
        Some(Self {
            audio,
            camera,
            screenshare,
        })
    }

    pub fn summary(&self) -> String {
        if self.uses_livekit() && !self.uses_sfu() {
            "LiveKit".into()
        } else if self.uses_sfu() && !self.uses_livekit() {
            "bbb-webrtc-sfu".into()
        } else if self.uses_livekit() && self.uses_sfu() {
            format!(
                "hybrid (audio={}, cam={}, screen={})",
                self.audio.as_str(),
                self.camera.as_str(),
                self.screenshare.as_str()
            )
        } else {
            "unknown".into()
        }
    }
}

/// Detected BigBlueButton server version & endpoint metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BbbServerVersion {
    pub major: Option<u32>,
    pub minor: Option<u32>,
    pub patch: Option<u32>,
    pub raw_version: Option<String>,
    pub api_version: Option<String>,
    pub plugin_sdk_version: Option<String>,
    pub graphql_ws_url: Option<String>,
    pub graphql_api_url: Option<String>,
    pub generation: BbbGeneration,
}

impl BbbServerVersion {
    /// Parses either the JSON (`{"response": ...}`, returned when `Content-Type: application/json`
    /// is sent like official BBB HTML5 `BBBWeb.index()`) or XML (`<response>...`) body of
    /// `GET /bigbluebutton/api`.
    pub fn parse_api_response(body: &str) -> Option<Self> {
        let trimmed = body.trim_start();
        if trimmed.starts_with('{')
            && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        {
            let r = val.get("response").unwrap_or(&val);
            let rc = r.get("returncode").and_then(Value::as_str)?;
            if !rc.eq_ignore_ascii_case("SUCCESS") {
                return None;
            }
            let get_str = |k: &str| {
                r.get(k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let raw_version = get_str("bbbVersion");
            let api_version = get_str("apiVersion").or_else(|| get_str("version"));
            let plugin_sdk_version = get_str("html5PluginSdkVersion");
            let graphql_ws_url = get_str("graphqlWebsocketUrl");
            let graphql_api_url = get_str("graphqlApiUrl");
            let mut info = Self {
                major: None,
                minor: None,
                patch: None,
                raw_version: raw_version.clone(),
                api_version,
                plugin_sdk_version: plugin_sdk_version.clone(),
                graphql_ws_url: graphql_ws_url.clone(),
                graphql_api_url,
                generation: BbbGeneration::Unknown,
            };
            if let Some(ref v) = raw_version {
                info.refine_from_server_string(v);
            }
            if info.generation == BbbGeneration::Unknown {
                if let Some(ref sdk) = plugin_sdk_version
                    && let Some((sdk_major, _, _)) = parse_semver_triple(sdk)
                    && sdk_major >= 1
                {
                    info.generation = BbbGeneration::V4;
                    info.major = Some(4);
                } else if graphql_ws_url.is_some() {
                    info.generation = BbbGeneration::V3;
                    info.major = Some(3);
                } else if info.api_version.is_some() {
                    info.generation = BbbGeneration::Legacy2x;
                    info.major = Some(2);
                }
            }
            return Some(info);
        }
        Self::parse_api_xml(body)
    }

    /// Parses `<response>` XML returned by `GET /bigbluebutton/api`.
    pub fn parse_api_xml(xml: &str) -> Option<Self> {
        let rc = extract_xml_tag(xml, "returncode")?;
        if !rc.eq_ignore_ascii_case("SUCCESS") {
            return None;
        }
        let raw_version = extract_xml_tag(xml, "bbbVersion").filter(|s| !s.is_empty());
        let api_version = extract_xml_tag(xml, "apiVersion")
            .or_else(|| extract_xml_tag(xml, "version"))
            .filter(|s| !s.is_empty());
        let plugin_sdk_version =
            extract_xml_tag(xml, "html5PluginSdkVersion").filter(|s| !s.is_empty());
        let graphql_ws_url = extract_xml_tag(xml, "graphqlWebsocketUrl").filter(|s| !s.is_empty());
        let graphql_api_url = extract_xml_tag(xml, "graphqlApiUrl").filter(|s| !s.is_empty());

        let mut info = Self {
            major: None,
            minor: None,
            patch: None,
            raw_version: raw_version.clone(),
            api_version,
            plugin_sdk_version: plugin_sdk_version.clone(),
            graphql_ws_url: graphql_ws_url.clone(),
            graphql_api_url,
            generation: BbbGeneration::Unknown,
        };

        if let Some(ref v) = raw_version {
            info.refine_from_server_string(v);
        }

        if info.generation == BbbGeneration::Unknown {
            if let Some(ref sdk) = plugin_sdk_version
                && let Some((sdk_major, _, _)) = parse_semver_triple(sdk)
                && sdk_major >= 1
            {
                info.generation = BbbGeneration::V4;
                info.major = Some(4);
            } else if graphql_ws_url.is_some() {
                info.generation = BbbGeneration::V3;
                info.major = Some(3);
            } else if info.api_version.is_some() {
                info.generation = BbbGeneration::Legacy2x;
                info.major = Some(2);
            }
        }

        Some(info)
    }

    /// Updates version fields from an explicit semver string (e.g. `"4.0.7"`, `"3.0.12-beta.1"`).
    pub fn refine_from_server_string(&mut self, ver: &str) {
        let trimmed = ver.trim();
        if trimmed.is_empty() {
            return;
        }
        self.raw_version = Some(trimmed.to_string());
        if let Some((maj, min, pat)) = parse_semver_triple(trimmed) {
            self.major = Some(maj);
            self.minor = min;
            self.patch = pat;
            self.generation = match maj {
                4.. => BbbGeneration::V4,
                3 => BbbGeneration::V3,
                _ => BbbGeneration::Legacy2x,
            };
        }
    }

    /// Marks the server as at least BBB 4.0 when multi-room `user_current.livekitRooms` succeeds.
    pub fn mark_v4_from_livekit_rooms(&mut self) {
        if self.generation != BbbGeneration::V4 {
            self.generation = BbbGeneration::V4;
            if self.major.is_none_or(|m| m < 4) {
                self.major = Some(4);
            }
        }
    }

    /// Human-readable server label for probe banners & status tooltips.
    pub fn label(&self) -> String {
        if let Some(ref raw) = self.raw_version {
            return format!("BigBlueButton {raw}");
        }
        match self.generation {
            BbbGeneration::V4 => "BigBlueButton 4.0+".into(),
            BbbGeneration::V3 => "BigBlueButton 3.0+".into(),
            BbbGeneration::Legacy2x => "BigBlueButton 2.x (unsupported)".into(),
            BbbGeneration::Unknown => "BigBlueButton 3.0+".into(),
        }
    }

    pub fn is_supported(&self) -> bool {
        self.generation != BbbGeneration::Legacy2x
    }
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}

fn parse_semver_triple(s: &str) -> Option<(u32, Option<u32>, Option<u32>)> {
    let core = s
        .trim()
        .trim_start_matches('v')
        .split(['-', '+', ' '])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().and_then(|p| p.parse::<u32>().ok());
    let patch = parts.next().and_then(|p| p.parse::<u32>().ok());
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_bbb_40_when_bbb_version_tag_is_hidden_like_blindside_networks() {
        let xml = r#"<response>
<returncode>SUCCESS</returncode>
<version>2.0</version>
<apiVersion>2.0</apiVersion>
<bbbVersion></bbbVersion>
<html5PluginSdkVersion>1.0.0-beta.3</html5PluginSdkVersion>
<graphqlWebsocketUrl>wss://eydb10130.reu1.blindsidenetworks.com/graphql</graphqlWebsocketUrl>
<graphqlApiUrl>https://eydb10130.reu1.blindsidenetworks.com/api/rest</graphqlApiUrl>
</response>"#;
        let info = BbbServerVersion::parse_api_xml(xml).expect("parse BBB 4.0 XML");
        assert_eq!(info.generation, BbbGeneration::V4);
        assert_eq!(info.major, Some(4));
        assert_eq!(
            info.graphql_ws_url.as_deref(),
            Some("wss://eydb10130.reu1.blindsidenetworks.com/graphql")
        );
        assert_eq!(info.label(), "BigBlueButton 4.0+");
        assert!(info.is_supported());
    }

    #[test]
    fn detects_explicit_bbb_30_40_and_legacy_2x_versions() {
        let v3 = BbbServerVersion::parse_api_xml(
            "<response><returncode>SUCCESS</returncode><version>2.0</version><bbbVersion>3.0.12</bbbVersion><html5PluginSdkVersion>0.0.85</html5PluginSdkVersion><graphqlWebsocketUrl>wss://bbb3.example/graphql</graphqlWebsocketUrl></response>",
        )
        .unwrap();
        assert_eq!(v3.generation, BbbGeneration::V3);
        assert_eq!((v3.major, v3.minor, v3.patch), (Some(3), Some(0), Some(12)));
        assert_eq!(v3.label(), "BigBlueButton 3.0.12");

        let v4 = BbbServerVersion::parse_api_xml(
            "<response><returncode>SUCCESS</returncode><version>2.0</version><bbbVersion>4.0.7</bbbVersion><graphqlWebsocketUrl>wss://bbb4.example/graphql</graphqlWebsocketUrl></response>",
        )
        .unwrap();
        assert_eq!(v4.generation, BbbGeneration::V4);
        assert_eq!(v4.label(), "BigBlueButton 4.0.7");

        let v2 = BbbServerVersion::parse_api_xml(
            "<response><returncode>SUCCESS</returncode><version>2.0</version><apiVersion>2.0</apiVersion><bbbVersion>2.7.14</bbbVersion></response>",
        )
        .unwrap();
        assert_eq!(v2.generation, BbbGeneration::Legacy2x);
        assert!(!v2.is_supported());
    }

    #[test]
    fn decodes_bridge_metadata_from_livekit_jwt() {
        let payload = serde_json::json!({
            "metadata": r#"{"bbb_audioBridge":"livekit","bbb_cameraBridge":"livekit","bbb_screenShareBridge":"livekit"}"#,
            "sub": "w_test"
        });
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{b64}.sig");
        let bridges = BbbMediaBridges::from_livekit_jwt(&jwt).expect("decode JWT bridges");
        assert!(bridges.uses_livekit());
        assert!(!bridges.uses_sfu());
        assert_eq!(bridges.summary(), "LiveKit");
    }
}
