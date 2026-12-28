//! UX Regression Round 31:
//! - R31.1: Device Hot-Plug Auto-Refresh (Settings dropdowns update live, preserve selection on add,
//!   and fall back cleanly to System Default when an active device is unplugged).
//! - R31.2: BBB Presentation Slide Navigation & File Upload (toolbar counter + Prev/Next sensitivity
//!   + real mock BBB slide step + PDF upload roundtrip).
//! - R31.3: Custom Virtual Background Image Picker (validated PNG thumbnail + filename badge +
//!   corrupt-file error guard preserving active effect + Clear reset + Pre-Join browse sync).

use super::*;
use conflux_media::{DeviceSnapshot, MediaDeviceInfo};
use std::time::Duration;

fn should_run(id: &str) -> bool {
    match std::env::var("CONFLUX_UX_FILTER") {
        Ok(f) if !f.trim().is_empty() => f
            .split(',')
            .map(str::trim)
            .any(|tok| !tok.is_empty() && id.starts_with(tok)),
        _ => true,
    }
}

async fn tick() {
    glib::timeout_future(Duration::from_millis(60)).await;
}

fn dropdown_items(dd: &gtk4::DropDown) -> Vec<String> {
    dd.model()
        .and_then(|m| m.downcast::<gtk4::StringList>().ok())
        .map(|sl| {
            (0..sl.n_items())
                .filter_map(|i| sl.string(i).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) async fn run_rounds_31(
    h: &TestHarnessHandles,
    failures: &mut Vec<String>,
    ran_cases: &mut usize,
) {
    let ui_tx = h.ui_tx.clone();

    // =========================================================================
    // R31.1: Device Hot-Plug Auto-Refresh
    // =========================================================================
    if should_run("R31.1") {
        *ran_cases += 1;
        let snap1 = DeviceSnapshot {
            mics: vec![
                MediaDeviceInfo {
                    display_name: "Built-in Mic".into(),
                    device_class: "Audio/Source".into(),
                    target_object: Some("mic-builtin".into()),
                },
                MediaDeviceInfo {
                    display_name: "USB Headset Pro".into(),
                    device_class: "Audio/Source".into(),
                    target_object: Some("mic-usb-99".into()),
                },
            ],
            speakers: vec![MediaDeviceInfo {
                display_name: "USB Headset Audio".into(),
                device_class: "Audio/Sink".into(),
                target_object: Some("spk-usb-99".into()),
            }],
            cameras: vec![MediaDeviceInfo {
                display_name: "Logi 1080p Cam".into(),
                device_class: "Video/Source".into(),
                target_object: Some("/dev/video4".into()),
            }],
        };
        let _ = ui_tx.send(UiMsg::DevicesChanged(snap1)).await;
        tick().await;

        let mics_after_plug = dropdown_items(&h.mic_dropdown);
        let spks_after_plug = dropdown_items(&h.speaker_dropdown);
        let cams_after_plug = dropdown_items(&h.camera_dropdown);

        // Select USB Headset Pro mic (index 2)
        h.mic_dropdown.set_selected(2);
        tick().await;
        let selected_before = h.media.borrow().selected_mic.clone();

        // Plug in a third Bluetooth mic -> USB Headset Pro shifts to index 3 and stays selected!
        let snap2 = DeviceSnapshot {
            mics: vec![
                MediaDeviceInfo {
                    display_name: "Bluetooth Buds".into(),
                    device_class: "Audio/Source".into(),
                    target_object: Some("mic-bt-101".into()),
                },
                MediaDeviceInfo {
                    display_name: "Built-in Mic".into(),
                    device_class: "Audio/Source".into(),
                    target_object: Some("mic-builtin".into()),
                },
                MediaDeviceInfo {
                    display_name: "USB Headset Pro".into(),
                    device_class: "Audio/Source".into(),
                    target_object: Some("mic-usb-99".into()),
                },
            ],
            speakers: Vec::new(),
            cameras: Vec::new(),
        };
        let _ = ui_tx.send(UiMsg::DevicesChanged(snap2)).await;
        tick().await;
        let idx_preserved = h.mic_dropdown.selected();
        let target_preserved = h.media.borrow().selected_mic.clone();

        // Unplug USB Headset Pro -> must gracefully fall back to index 0 (System Default)
        let snap3 = DeviceSnapshot {
            mics: vec![MediaDeviceInfo {
                display_name: "Built-in Mic".into(),
                device_class: "Audio/Source".into(),
                target_object: Some("mic-builtin".into()),
            }],
            speakers: Vec::new(),
            cameras: Vec::new(),
        };
        let _ = ui_tx.send(UiMsg::DevicesChanged(snap3)).await;
        tick().await;
        let idx_after_unplug = h.mic_dropdown.selected();
        let target_after_unplug = h.media.borrow().selected_mic.clone();

        if !mics_after_plug.iter().any(|s| s == "USB Headset Pro")
            || !spks_after_plug.iter().any(|s| s == "USB Headset Audio")
            || !cams_after_plug.iter().any(|s| s == "Logi 1080p Cam")
            || selected_before.as_deref() != Some("mic-usb-99")
            || idx_preserved != 3
            || target_preserved.as_deref() != Some("mic-usb-99")
            || idx_after_unplug != 0
            || target_after_unplug.is_some()
        {
            failures.push(format!(
                "R31.1: device hot-plug reconciliation mismatch (mics={mics_after_plug:?}, spks={spks_after_plug:?}, cams={cams_after_plug:?}, sel_before={selected_before:?}, idx_pres={idx_preserved}, target_pres={target_preserved:?}, idx_unplug={idx_after_unplug}, target_unplug={target_after_unplug:?})"
            ));
        }
    }

    // =========================================================================
    // R31.2: BBB Presentation Slide Navigation & File Upload
    // =========================================================================
    if should_run("R31.2") {
        *ran_cases += 1;

        struct MockPresCtrl {
            ui_tx: async_channel::Sender<UiMsg>,
            pages_set: Arc<std::sync::Mutex<Vec<u32>>>,
            uploads: Arc<std::sync::Mutex<Vec<(String, usize)>>>,
        }

        impl conflux_core::PresentationController for MockPresCtrl {
            fn set_slide_page<'life0, 'async_trait>(
                &'life0 self,
                page_num: u32,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                self.pages_set.lock().unwrap().push(page_num);
                let tx = self.ui_tx.clone();
                Box::pin(async move {
                    let _ = tx
                        .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                            conflux_core::PresentationSlide {
                                presentation_id: "pres-ux".into(),
                                page_id: format!("pres-ux/{page_num}"),
                                presentation_name: "Deck.pdf".into(),
                                page_num,
                                total_pages: 5,
                                image_url: None,
                                image_bytes: None,
                                width: 1280.0,
                                height: 720.0,
                                annotations: Vec::new(),
                            },
                        )))
                        .await;
                    Ok(())
                })
            }

            fn upload_presentation<'life0, 'async_trait>(
                &'life0 self,
                filename: String,
                data: Vec<u8>,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                self.uploads
                    .lock()
                    .unwrap()
                    .push((filename.clone(), data.len()));
                let tx = self.ui_tx.clone();
                Box::pin(async move {
                    let _ = tx
                        .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                            conflux_core::PresentationSlide {
                                presentation_id: "pres-uploaded".into(),
                                page_id: "pres-uploaded/1".into(),
                                presentation_name: filename,
                                page_num: 1,
                                total_pages: 3,
                                image_url: None,
                                image_bytes: None,
                                width: 1280.0,
                                height: 720.0,
                                annotations: Vec::new(),
                            },
                        )))
                        .await;
                    Ok(())
                })
            }
        }

        struct MockPresBackend {
            ctrl: Arc<MockPresCtrl>,
        }

        impl conflux_core::MeetingBackend for MockPresBackend {
            fn protocol_id(&self) -> &'static str {
                "bbb"
            }
            fn display_name(&self) -> &'static str {
                "BigBlueButton 3.0"
            }
            fn capabilities(&self) -> conflux_core::Capabilities {
                conflux_core::Capabilities {
                    whiteboard_draw: true,
                    ..Default::default()
                }
            }
            fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ConferenceEvent> {
                let (_tx, rx) = tokio::sync::broadcast::channel(1);
                rx
            }
            fn probe<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _url: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = conflux_core::CoreResult<conflux_core::BackendProbeReport>,
                        > + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Err(conflux_core::CoreError::NotConnected) })
            }
            fn join<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 mut self,
                _url: &'life1 str,
                _name: &'life2 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                'life2: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }
            fn send_chat<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _text: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }
            fn send_typing<'life0, 'async_trait>(
                &'life0 self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }
            fn leave<'life0, 'async_trait>(
                &'life0 mut self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = conflux_core::CoreResult<()>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }
            fn presentation_controller(
                &self,
            ) -> Option<Arc<dyn conflux_core::PresentationController>> {
                Some(Arc::clone(&self.ctrl) as Arc<dyn conflux_core::PresentationController>)
            }
        }

        let pages_set = Arc::new(std::sync::Mutex::new(Vec::new()));
        let uploads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ctrl = Arc::new(MockPresCtrl {
            ui_tx: ui_tx.clone(),
            pages_set: Arc::clone(&pages_set),
            uploads: Arc::clone(&uploads),
        });
        {
            let backend_slot = Arc::clone(&h.active_backend);
            let backend_box: Box<dyn conflux_core::MeetingBackend> =
                Box::new(MockPresBackend { ctrl });
            h.rt.block_on(async move {
                *backend_slot.lock().await = Some(backend_box);
            });
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(conflux_core::Capabilities {
                whiteboard_draw: true,
                ..Default::default()
            }))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::PresentationUpdated(
                conflux_core::PresentationSlide {
                    presentation_id: "pres-ux".into(),
                    page_id: "pres-ux/1".into(),
                    presentation_name: "Deck.pdf".into(),
                    page_num: 1,
                    total_pages: 5,
                    image_url: None,
                    image_bytes: None,
                    width: 1280.0,
                    height: 720.0,
                    annotations: Vec::new(),
                },
            )))
            .await;
        tick().await;
        tick().await;

        let ready = h.pres_page_label.text() == "1 / 5"
            && h.whiteboard_draw_bar.is_visible()
            && h.pres_upload_btn.is_visible()
            && h.pres_upload_btn.is_sensitive();
        let prev_disabled_at_1 = !h.pres_prev_btn.is_sensitive();
        let next_enabled_at_1 = h.pres_next_btn.is_sensitive();

        // Click Next Slide -> advances to 2 / 5 and enables Prev Slide
        h.pres_next_btn.emit_clicked();
        let mut reached_2 = false;
        for _ in 0..30 {
            tick().await;
            if h.pres_page_label.text() == "2 / 5" && h.pres_prev_btn.is_sensitive() {
                reached_2 = true;
                break;
            }
        }

        // Upload a local PDF presentation -> updates toolbar to 1 / 3
        let tmp_pdf =
            std::env::temp_dir().join(format!("conflux-ux-pres-{}.pdf", std::process::id()));
        let _ = std::fs::write(&tmp_pdf, b"%PDF-1.4\n1 0 obj <<>> endobj\n%%EOF\n");
        (h.upload_presentation)(tmp_pdf.clone());

        let mut uploaded_ok = false;
        for _ in 0..40 {
            tick().await;
            if h.pres_page_label.text() == "1 / 3" {
                uploaded_ok = true;
                break;
            }
        }
        let _ = std::fs::remove_file(&tmp_pdf);
        let recorded_pages = pages_set.lock().unwrap().clone();
        let recorded_uploads = uploads.lock().unwrap().clone();

        {
            let backend_slot = Arc::clone(&h.active_backend);
            h.rt.block_on(async move {
                *backend_slot.lock().await = None;
            });
        }
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::PresentationCleared))
            .await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Left,
            )))
            .await;
        tick().await;

        if !ready
            || !prev_disabled_at_1
            || !next_enabled_at_1
            || !reached_2
            || !uploaded_ok
            || recorded_pages != vec![2]
            || recorded_uploads.len() != 1
        {
            failures.push(format!(
                "R31.2: BBB presentation controls failed (ready={ready}, prev_dis={prev_disabled_at_1}, next_en={next_enabled_at_1}, reached_2={reached_2}, uploaded_ok={uploaded_ok}, pages={recorded_pages:?}, uploads={recorded_uploads:?})"
            ));
        }
    }

    // =========================================================================
    // R31.3: Custom Virtual Background Image Picker (Thumbnail, Error Guard, Clear)
    // =========================================================================
    if should_run("R31.3") {
        *ran_cases += 1;
        let dir = std::env::temp_dir().join(format!("conflux-ux-bg-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let good_png = dir.join("studio-wall.png");
        let bad_png = dir.join("broken.png");

        // Write a tiny valid 16x16 PNG using minimal raw PNG encoder (no extra test crate needed)
        // or via gdk_pixbuf which GTK4 already links!
        let pix =
            gtk4::gdk_pixbuf::Pixbuf::new(gtk4::gdk_pixbuf::Colorspace::Rgb, false, 8, 32, 24)
                .expect("create test pixbuf");
        pix.fill(0x336699ff);
        pix.savev(&good_png, "png", &[]).expect("save test PNG");
        std::fs::write(&bad_png, b"corrupt-not-png").expect("write corrupt file");

        let ok_res = (h.apply_custom_bg)(good_png.clone());
        tick().await;
        let card_vis = h.bg_custom_card.get_visible();
        let has_thumb = h.bg_custom_thumb.paintable().is_some();
        let lbl_text = h.bg_custom_name_lbl.text().to_string();
        let eff_is_good = *h.media.borrow().background_effect.read().unwrap()
            == BackgroundEffect::Image(good_png.clone());
        let prejoin_dd_is_6 = h.prejoin_bg_dropdown.selected() == 6;
        let prejoin_browse_vis = h.prejoin_bg_browse_btn.is_visible();

        // Corrupt image must return Err and preserve the previous valid BackgroundEffect
        let bad_res = (h.apply_custom_bg)(bad_png.clone());
        tick().await;
        let eff_preserved_after_err = *h.media.borrow().background_effect.read().unwrap()
            == BackgroundEffect::Image(good_png.clone());
        let err_lbl_has_class = h.bg_custom_name_lbl.has_css_class("error");

        // Clear button resets cleanly to Off and hides preview card & Pre-Join browse button
        h.bg_custom_clear_btn.emit_clicked();
        tick().await;
        let cleared_eff =
            *h.media.borrow().background_effect.read().unwrap() == BackgroundEffect::Off;
        let card_hidden_after_clear = !h.bg_custom_card.get_visible();
        let browse_hidden_after_clear = !h.prejoin_bg_browse_btn.is_visible();

        let _ = std::fs::remove_dir_all(&dir);

        if ok_res.is_err()
            || !card_vis
            || !has_thumb
            || !lbl_text.contains("studio-wall.png")
            || !lbl_text.contains("32×24")
            || !eff_is_good
            || !prejoin_dd_is_6
            || !prejoin_browse_vis
            || bad_res.is_ok()
            || !eff_preserved_after_err
            || !err_lbl_has_class
            || !cleared_eff
            || !card_hidden_after_clear
            || !browse_hidden_after_clear
        {
            failures.push(format!(
                "R31.3: custom background picker mismatch (ok={ok_res:?}, card_vis={card_vis}, has_thumb={has_thumb}, lbl={lbl_text:?}, eff_good={eff_is_good}, dd6={prejoin_dd_is_6}, browse_vis={prejoin_browse_vis}, bad_res={bad_res:?}, preserved={eff_preserved_after_err}, err_cls={err_lbl_has_class}, cleared={cleared_eff}, card_hid={card_hidden_after_clear}, browse_hid={browse_hidden_after_clear})"
            ));
        }
    }

    // =========================================================================
    // R31.4: Auto-Assign Virtual Background Rules (Pre-Join Preview + Breakout
    // Switch + Main-Room & Default Restore without Overwriting Default Setting)
    // =========================================================================
    if should_run("R31.4") {
        *ran_cases += 1;
        // Start with default background = SoftBlur
        h.bg_soft_radio.set_active(true);
        tick().await;
        let saved_default_before = h.media.borrow().settings.background_effect.clone();

        // Add Rule 1: Conference matching "client*" -> ModernOffice (idx 3)
        h.bg_rule_pattern_entry.set_text("client*");
        h.bg_rule_scope_dropdown.set_selected(1); // Conference
        h.bg_rule_effect_dropdown.set_selected(3); // ModernOffice
        tick().await;
        h.bg_rule_add_btn.emit_clicked();
        tick().await;

        // Add Rule 2: Breakout matching "🚀 Design" -> WarmStudio (idx 4)
        h.bg_rule_pattern_entry.set_text("🚀 Design");
        h.bg_rule_scope_dropdown.set_selected(2); // Breakout
        h.bg_rule_effect_dropdown.set_selected(4); // WarmStudio
        tick().await;
        h.bg_rule_add_btn.emit_clicked();
        tick().await;

        let rule_count = h.media.borrow().settings.background_rules.len();
        let has_list_rows = h.bg_rules_list.first_child().is_some();

        // 1. Typing matching URL on Pre-Join previews ModernOffice immediately WITHOUT mutating default setting!
        h.url_entry
            .set_text("https://bbb.example.org/b/client-acme");
        tick().await;
        let prejoin_live_eff = h.media.borrow().background_effect.read().unwrap().clone();
        let prejoin_dd_office = h.prejoin_bg_dropdown.selected() == 3;
        let default_unchanged_prejoin =
            h.media.borrow().settings.background_effect == saved_default_before;

        // 2. Simulate entering meeting + joining matching breakout room "🚀 Design Room" -> switches to WarmStudio
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Connected,
            )))
            .await;
        tick().await;
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomJoined {
                room_id: "br-1".into(),
                room_name: "🚀 Design Room".into(),
            }))
            .await;
        tick().await;
        let breakout_live_eff = h.media.borrow().background_effect.read().unwrap().clone();

        // 3. Leaving breakout restores main room's matched ModernOffice (since URL still matches "client*")
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::BreakoutRoomLeft))
            .await;
        tick().await;
        let restored_main_eff = h.media.borrow().background_effect.read().unwrap().clone();

        // 4. Leaving meeting & switching URL to an unmatched room restores saved default (SoftBlur)
        let _ = ui_tx
            .send(UiMsg::Conference(ConferenceEvent::StateChanged(
                ConferenceState::Left,
            )))
            .await;
        tick().await;
        h.url_entry
            .set_text("https://bbb.example.org/b/internal-standup");
        tick().await;
        let restored_default_eff = h.media.borrow().background_effect.read().unwrap().clone();
        let default_still_intact =
            h.media.borrow().settings.background_effect == saved_default_before;

        // 5. Verify two distinct custom-image rules clear pending_custom_image between adds
        //    and expose Choose Image… button so each rule can have its own custom image
        let img_a = std::path::PathBuf::from("/tmp/rule_a.png");
        let img_b = std::path::PathBuf::from("/tmp/rule_b.png");
        *h.bg_rule_pending_image.borrow_mut() = Some(img_a.clone());
        h.bg_rule_effect_dropdown.set_selected(6); // Custom Image…
        h.bg_rule_scope_dropdown.set_selected(2); // Breakout
        h.bg_rule_pattern_entry.set_text("Room A");
        tick().await;
        let browse_visible_on_custom = h.bg_rule_browse_btn.get_visible();
        h.bg_rule_add_btn.emit_clicked();
        tick().await;
        let pending_cleared_after_add = h.bg_rule_pending_image.borrow().is_none();

        *h.bg_rule_pending_image.borrow_mut() = Some(img_b.clone());
        h.bg_rule_pattern_entry.set_text("Room B");
        tick().await;
        h.bg_rule_add_btn.emit_clicked();
        tick().await;
        let custom_rules_distinct = {
            let rules = &h.media.borrow().settings.background_rules;
            rules.len() == 4
                && rules[2].background_effect == BackgroundEffect::Image(img_a).as_key()
                && rules[3].background_effect == BackgroundEffect::Image(img_b).as_key()
        };

        // Clean up rules & reset background back to Off
        h.media.borrow_mut().settings.background_rules.clear();
        h.bg_rule_effect_dropdown.set_selected(3);
        h.bg_off_radio.set_active(true);
        h.url_entry.set_text("");
        tick().await;

        if rule_count != 2
            || !has_list_rows
            || prejoin_live_eff
                != BackgroundEffect::Preset(conflux_media::BackgroundPreset::ModernOffice)
            || !prejoin_dd_office
            || !default_unchanged_prejoin
            || breakout_live_eff
                != BackgroundEffect::Preset(conflux_media::BackgroundPreset::WarmStudio)
            || restored_main_eff
                != BackgroundEffect::Preset(conflux_media::BackgroundPreset::ModernOffice)
            || restored_default_eff != BackgroundEffect::SoftBlur
            || !default_still_intact
            || !browse_visible_on_custom
            || !pending_cleared_after_add
            || !custom_rules_distinct
        {
            failures.push(format!(
                "R31.4: auto-assign background rules mismatch (rules={rule_count}, rows={has_list_rows}, prejoin={prejoin_live_eff:?}, dd3={prejoin_dd_office}, def_ok={default_unchanged_prejoin}, br={breakout_live_eff:?}, main={restored_main_eff:?}, def_restored={restored_default_eff:?}, def_intact={default_still_intact}, browse_vis={browse_visible_on_custom}, cleared={pending_cleared_after_add}, distinct={custom_rules_distinct})"
            ));
        }
    }

    // R31.5: Protocol-native clickable reaction emojis & direct dock Minimal Mode toggle
    if should_run("R31.5") {
        *ran_cases += 1;
        fn collect_popover_btn_labels(w: &gtk4::Widget, out: &mut Vec<String>) {
            if let Ok(b) = w.clone().downcast::<gtk4::Button>()
                && let Some(lbl) = b.label()
            {
                out.push(lbl.to_string());
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                collect_popover_btn_labels(&child, out);
                c = child.next_sibling();
            }
        }
        let get_labels = |btn: &gtk4::MenuButton| -> Vec<String> {
            let mut out = Vec::new();
            if let Some(pop) = btn.popover() {
                collect_popover_btn_labels(pop.upcast_ref(), &mut out);
            }
            out
        };

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::bbb_backend::bbb_capabilities(true),
            ))
            .await;
        tick().await;
        let bbb_vis = h.reactions_btn.get_visible();
        let bbb_labels = get_labels(&h.reactions_btn);

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::jitsi_backend::jitsi_capabilities(true),
            ))
            .await;
        tick().await;
        let jitsi_labels = get_labels(&h.reactions_btn);

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::matrix_backend::matrix_capabilities(),
            ))
            .await;
        tick().await;
        let matrix_labels = get_labels(&h.reactions_btn);

        let _ = ui_tx
            .send(UiMsg::CapabilitiesUpdated(
                conflux_core::livekit_backend::livekit_capabilities(),
            ))
            .await;
        tick().await;
        let lk_hidden = !h.reactions_btn.get_visible() && get_labels(&h.reactions_btn).is_empty();

        // Presenter Minimal Mode button must be directly mounted on the main floating dock (not
        // hidden inside the More popover), so switching from Minimal -> Full Window keeps it 1-click.
        let on_main_dock = h
            .presenter_dock_btn
            .parent()
            .is_some_and(|p| p == h.share_btn.parent().unwrap());

        if !bbb_vis
            || bbb_labels != vec!["😃", "😐", "🙁", "👎", "👍", "👏"]
            || jitsi_labels != vec!["👍", "👏", "😀", "😮", "🙁", "😶"]
            || matrix_labels.len() != 17
            || !lk_hidden
            || !on_main_dock
        {
            failures.push(format!(
                "R31.5: protocol reaction palette / dock minimal mode mismatch (bbb_vis={bbb_vis}, bbb={bbb_labels:?}, jitsi={jitsi_labels:?}, matrix_n={}, lk_hidden={lk_hidden}, on_main_dock={on_main_dock})",
                matrix_labels.len()
            ));
        }
    }
}
