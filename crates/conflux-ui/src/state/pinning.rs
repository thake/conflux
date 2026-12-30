use super::{LayoutMode, MediaState, is_screen_share_tile};

impl MediaState {
    /// Toggles pin state for `ssrc`. Clicking an already-pinned tile explicitly unpins it
    /// (including screen shares). Adding a new pin rotates out only the oldest non-screenshare
    /// pin once 4 tiles are pinned, NEVER rotating an active screen share out of `pinned_ssrcs`.
    pub(crate) fn toggle_pin_tile(&mut self, ssrc: u32) {
        if let Some(pos) = self.pinned_ssrcs.iter().position(|&s| s == ssrc) {
            self.pinned_ssrcs.remove(pos);
            return;
        }
        let is_ss = |s: u32| -> bool {
            self.remote_tiles
                .iter()
                .find(|t| t.ssrc == s)
                .map(|t| is_screen_share_tile(t.ssrc, &t.label))
                .unwrap_or_else(|| is_screen_share_tile(s, ""))
        };
        if self.pinned_ssrcs.len() >= 4 {
            if let Some(evict_idx) = self.pinned_ssrcs.iter().position(|&s| !is_ss(s)) {
                self.pinned_ssrcs.remove(evict_idx);
            } else if !is_ss(ssrc) {
                // All 4 pin slots are occupied by protected screen shares: do not grow unbounded.
                return;
            }
        }
        self.pinned_ssrcs.push(ssrc);
        if self.layout_mode == LayoutMode::Gallery {
            self.layout_mode = self.settings.pinned_layout_mode();
            self.stage_page = 0;
        }
    }

    /// Automatically pins a newly arrived remote screen-share tile and promotes `Gallery` ->
    /// `self.settings.pinned_layout_mode()` so any remote screen share opens large in spotlight
    /// without manual clicking.
    ///
    /// Returns `Some(target_mode)` when `layout_mode` switched from `Gallery` so callers can
    /// programmatically sync the View menu radio button without overwriting `default_layout`.
    pub(crate) fn auto_pin_screenshare_tile(&mut self, ssrc: u32) -> Option<LayoutMode> {
        let active_screen_ssrcs: std::collections::HashSet<u32> = self
            .remote_tiles
            .iter()
            .filter(|t| is_screen_share_tile(t.ssrc, &t.label))
            .map(|t| t.ssrc)
            .collect();
        self.pinned_ssrcs
            .retain(|s| active_screen_ssrcs.contains(s));
        if !self.pinned_ssrcs.contains(&ssrc) {
            self.pinned_ssrcs.push(ssrc);
        }
        self.stage_page = 0;
        if self.layout_mode == LayoutMode::Gallery {
            let target = self.settings.pinned_layout_mode();
            self.layout_before_auto_screenshare
                .get_or_insert(LayoutMode::Gallery);
            self.layout_mode = target;
            Some(target)
        } else {
            None
        }
    }

    /// Restores the pre-screenshare layout (e.g. `Gallery`) once no remote screen shares remain
    /// and the user has no remaining manual pins.
    pub(crate) fn maybe_restore_layout_after_screenshare(&mut self) -> Option<LayoutMode> {
        let has_remote_share = (self.stage_content_active && !self.stage_is_whiteboard)
            || self
                .remote_tiles
                .iter()
                .any(|t| is_screen_share_tile(t.ssrc, &t.label));
        if has_remote_share {
            return None;
        }
        if !self.pinned_ssrcs.is_empty() {
            // User explicitly pinned another participant during the share; keep their current
            // layout and discard the stale pre-screenshare snapshot so a later unrelated unpin
            // does not unexpectedly yank them back to Gallery.
            self.layout_before_auto_screenshare = None;
            return None;
        }
        let prev = self.layout_before_auto_screenshare.take()?;
        self.layout_mode = prev;
        self.stage_page = 0;
        Some(prev)
    }

    /// Pure state transition clearing Minimal Presenter Mode flags and returning whether the main
    /// window was hidden for sharing. Callers MUST drop the `RefCell` borrow BEFORE calling
    /// `main_window.set_visible(true)` / `main_window.present()`.
    pub(crate) fn take_restore_main_window(&mut self) -> bool {
        self.main_window_hold_guard = None;
        std::mem::replace(&mut self.main_window_hidden_for_share, false)
    }
}
