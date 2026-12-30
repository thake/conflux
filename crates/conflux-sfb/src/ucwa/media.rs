use super::*;

impl UcwaClient {
    pub async fn add_audio_video(
        &self,
        add_av_url: &str,
        auth: &UcwaAuth,
        sdp_offer: &str,
    ) -> Result<()> {
        let sdp_b64 = B64.encode(sdp_offer.as_bytes());
        let payload = json!({
            "operationId": Uuid::new_v4().to_string(),
            "sessionContext": Uuid::new_v4().to_string(),
            "_links": {
                "mediaOffer": {
                    "href": format!("data:application/sdp;base64,{sdp_b64}")
                }
            }
        });
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(add_av_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            add_av_url,
        )
        .json(&payload)
        .send()
        .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "addAudioVideo failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        info!("Sent UCWA addAudioVideo invitation with SDES-SRTP SDP offer");
        Ok(())
    }

    /// Sends a mid-call UCWA `audioVideoSession/renegotiations` SDP offer (e.g. toggling `m=video`
    /// between `a=sendrecv` and `a=recvonly` when starting or stopping the local camera).
    pub async fn renegotiate_audio_video(
        &self,
        renegotiations_url: &str,
        auth: &UcwaAuth,
        sdp_offer: &str,
    ) -> Result<()> {
        let sep = if renegotiations_url.contains('?') {
            '&'
        } else {
            '?'
        };
        let url = format!("{renegotiations_url}{sep}operationId={}", Uuid::new_v4());
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(&url))
                .header(reqwest::header::ACCEPT, "application/json"),
            &url,
        )
        .header(reqwest::header::CONTENT_TYPE, "application/sdp")
        .body(sdp_offer.to_string())
        .send()
        .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "audioVideo renegotiation failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        info!(
            url = %conflux_common::redact_url_secrets(&url),
            "Sent UCWA audioVideoSession renegotiation SDP offer"
        );
        Ok(())
    }

    /// Joins the conference's RDP `applicationSharing` modality (`viewer` role) via UCWA 2.0
    /// `addApplicationSharing` (`POST .../communication/applicationSharingInvitations?conversation=...`).
    pub async fn add_application_sharing(
        &self,
        add_as_url: &str,
        auth: &UcwaAuth,
        sdp_offer: &str,
    ) -> Result<()> {
        let sdp_b64 = B64.encode(sdp_offer.as_bytes());
        let payload = json!({
            "operationId": Uuid::new_v4().to_string(),
            "sessionContext": Uuid::new_v4().to_string(),
            "_links": {
                "mediaOffer": {
                    "href": format!("data:application/sdp;base64,{sdp_b64}")
                }
            }
        });
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(add_as_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            add_as_url,
        )
        .json(&payload)
        .send()
        .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "addApplicationSharing failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        info!("Sent UCWA addApplicationSharing invitation (viewer SDP offer)");
        Ok(())
    }

    /// Sends a UCWA `applicationSharingSession/renegotiations` SDP offer (`a=connection:existing` +
    /// `a=remote-candidates`) right after ICE-TCP connects, matching the official SfB client.
    pub async fn renegotiate_application_sharing(
        &self,
        renegotiations_url: &str,
        auth: &UcwaAuth,
        sdp_offer: &str,
    ) -> Result<()> {
        let sep = if renegotiations_url.contains('?') {
            '&'
        } else {
            '?'
        };
        let url = format!("{renegotiations_url}{sep}operationId={}", Uuid::new_v4());
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(&url))
                .header(reqwest::header::ACCEPT, "application/json"),
            &url,
        )
        .header(reqwest::header::CONTENT_TYPE, "application/sdp")
        .body(sdp_offer.to_string())
        .send()
        .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "applicationSharing renegotiation failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        info!(
            url = %conflux_common::redact_url_secrets(&url),
            "Sent UCWA applicationSharingSession renegotiation SDP offer"
        );
        Ok(())
    }

    /// Terminates the active `applicationSharing` session (`POST .../applicationSharing/terminate`).
    pub async fn stop_application_sharing(&self, stop_url: &str, auth: &UcwaAuth) -> Result<()> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(stop_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            stop_url,
        )
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .body(Vec::new())
        .send()
        .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::MediaNegotiation(format!(
                "stopApplicationSharing failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        info!(
            url = %conflux_common::redact_url_secrets(stop_url),
            "Terminated UCWA applicationSharing session"
        );
        Ok(())
    }

    /// Enables the Messaging (IM / Meeting Chat) modality on an admitted conversation via `addMessaging`.
    pub async fn add_messaging(&self, add_messaging_url: &str, auth: &UcwaAuth) -> Result<()> {
        let payload = json!({
            "operationId": Uuid::new_v4().to_string(),
        });
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(add_messaging_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            add_messaging_url,
        )
        .json(&payload)
        .send()
        .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "addMessaging failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        info!("Requested UCWA addMessaging modality for meeting chat");
        Ok(())
    }

    /// Fetches a UCWA conversation or modality resource (`GET`) to discover nested `_links`
    /// such as `sendMessage`, `audioVideo`, or `applicationSharing`.
    pub async fn fetch_resource(&self, url: &str, auth: &UcwaAuth) -> Result<Value> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.get(url))
                .header(reqwest::header::ACCEPT, "application/json"),
            url,
        )
        .send()
        .await?;
        let status = resp.status();
        let body = read_response_text_limited(resp, MAX_UCWA_BODY_BYTES).await?;
        let safe_url = conflux_common::redact_url_secrets(url);
        if !status.is_success() {
            return Err(SfbError::Ucwa(format!(
                "GET {safe_url} failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        serde_json::from_str::<Value>(&body)
            .map_err(|e| SfbError::Ucwa(format!("invalid UCWA resource JSON from {safe_url}: {e}")))
    }

    /// Sends a plain-text IM message to the UCWA `sendMessage` link (`Content-Type: text/plain`).
    pub async fn send_chat_plain(&self, send_url: &str, auth: &UcwaAuth, text: &str) -> Result<()> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(send_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            send_url,
        )
        .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(text.to_string())
        .send()
        .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "UCWA sendMessage failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        Ok(())
    }

    /// Sends a UCWA 2.0 `setIsTyping` notification (`POST <setIsTyping_url>`) so other
    /// meeting participants see that the local user is currently composing a chat message.
    pub async fn send_is_typing(&self, set_is_typing_url: &str, auth: &UcwaAuth) -> Result<()> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(set_is_typing_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            set_is_typing_url,
        )
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .body(Vec::new())
        .send()
        .await?;
        if !resp.status().is_success() {
            warn!(status = %resp.status(), "UCWA setIsTyping returned non-success");
        }
        Ok(())
    }

    /// Executes a UCWA 2.0 / C3P conference organizer action (`POST <action_url>`) such as
    /// `mute`, `unmute`, `muteAll`, `admit` (admit lobby), `reject` (deny lobby), `eject`,
    /// or `promote` (assign presenter).
    pub async fn post_organizer_action(
        &self,
        action_url: &str,
        auth: &UcwaAuth,
        action_name: &str,
    ) -> Result<()> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.post(action_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            action_url,
        )
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .body(Vec::new())
        .send()
        .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_response_text_limited(resp, 32 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "UCWA organizer action '{action_name}' failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        Ok(())
    }

    /// Fetches MRAS ([MS-TURN]) relay credentials from UCWA `mediaRelayAccessToken`.
    pub async fn fetch_media_relay_token(
        &self,
        relay_url: &str,
        auth: &UcwaAuth,
    ) -> Result<MediaRelayAccessToken> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.get(relay_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            relay_url,
        )
        .send()
        .await?;
        let status = resp.status();
        let body = read_response_text_limited(resp, MAX_UCWA_BODY_BYTES).await?;
        if !status.is_success() {
            return Err(SfbError::MediaNegotiation(format!(
                "mediaRelayAccessToken failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        let raw: Value = serde_json::from_str(&body)
            .map_err(|e| SfbError::MediaNegotiation(format!("invalid MRAS JSON: {e}")))?;
        debug!(
            has_username = raw
                .get("userName")
                .or_else(|| raw.get("username"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty()),
            has_password = raw
                .get("password")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.is_empty()),
            "Fetched UCWA mediaRelayAccessToken"
        );

        let username = raw
            .get("userName")
            .or_else(|| raw.get("username"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let password = raw
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let duration = raw.get("duration").and_then(Value::as_u64).unwrap_or(480);

        let mut relays = Vec::new();
        let relay_arr = raw
            .pointer("/_embedded/mediaRelay")
            .or_else(|| raw.get("relays"))
            .or_else(|| raw.get("mediaRelays"))
            .and_then(Value::as_array);
        if let Some(arr) = relay_arr {
            for r in arr {
                if let Some(host) = r
                    .get("hostName")
                    .or_else(|| r.get("hostname"))
                    .or_else(|| r.get("host"))
                    .and_then(Value::as_str)
                {
                    relays.push(crate::media_negotiation::MediaRelayEndpoint {
                        host_name: host.to_string(),
                        udp_port: r
                            .get("udpPort")
                            .or_else(|| r.get("udp"))
                            .and_then(Value::as_u64)
                            .map(|p| p as u16),
                        tcp_port: r
                            .get("tcpPort")
                            .or_else(|| r.get("tcp"))
                            .and_then(Value::as_u64)
                            .map(|p| p as u16),
                        location: r
                            .get("location")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
            }
        }

        Ok(MediaRelayAccessToken {
            username,
            password,
            duration,
            relays,
        })
    }

    /// Fetches UCWA `mediaPolicies` (allowed audio/video/VbSS settings).
    pub async fn fetch_media_policies(
        &self,
        policies_url: &str,
        auth: &UcwaAuth,
    ) -> Result<MediaPolicies> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.get(policies_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            policies_url,
        )
        .send()
        .await?;
        let status = resp.status();
        let body = read_response_text_limited(resp, MAX_UCWA_BODY_BYTES).await?;
        if !status.is_success() {
            return Err(SfbError::MediaNegotiation(format!(
                "mediaPolicies failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        let raw: Value = serde_json::from_str(&body)
            .map_err(|e| SfbError::MediaNegotiation(format!("invalid mediaPolicies JSON: {e}")))?;
        debug!(?raw, "Fetched UCWA mediaPolicies");
        Ok(MediaPolicies {
            allow_ip_audio: raw
                .get("allowIPAudio")
                .or_else(|| raw.get("audio"))
                .and_then(|v| {
                    v.as_bool()
                        .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("Enabled")))
                }),
            allow_ip_video: raw
                .get("allowIPVideo")
                .or_else(|| raw.get("video"))
                .and_then(|v| {
                    v.as_bool()
                        .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("Enabled")))
                }),
            max_video_rate_allowed: raw
                .get("maxVideoRateAllowed")
                .and_then(Value::as_str)
                .map(str::to_string),
            raw,
        })
    }

    /// Negotiates media SDP / MRAS TURN credentials (when exposed by server/mock).
    pub async fn negotiate_media(
        &self,
        media_url: &str,
        auth: &UcwaAuth,
        req: &MediaNegotiationRequest,
    ) -> Result<MediaNegotiationResponse> {
        let resp = auth
            .apply(self.http.post(media_url))
            .json(req)
            .send()
            .await?;
        let status = resp.status();
        let body = read_response_text_limited(resp, MAX_UCWA_BODY_BYTES).await?;
        if !status.is_success() {
            return Err(SfbError::MediaNegotiation(format!(
                "media negotiation failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        serde_json::from_str::<MediaNegotiationResponse>(&body)
            .map_err(|e| SfbError::MediaNegotiation(format!("invalid media answer: {e}")))
    }

    /// Cleanly deletes the UCWA 2.0 application resource (`DELETE <app_self_url>`).
    pub async fn delete_application(&self, app_self_url: &str, auth: &UcwaAuth) -> Result<()> {
        let resp = with_ucwa_referer(
            auth.apply(self.http.delete(app_self_url))
                .header(reqwest::header::ACCEPT, "application/json"),
            app_self_url,
        )
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let body = read_response_text_limited(resp, 16 * 1024)
                .await
                .unwrap_or_default();
            return Err(SfbError::Ucwa(format!(
                "delete UCWA application failed ({status}): {}",
                truncate_error_excerpt(&body)
            )));
        }
        Ok(())
    }
}
