//! Headless GTK4 UI Memory-Safety & Reference-Cycle Regression Runner (`--memory-safety-test`).
//!
//! Invoked by `crates/conflux-ui/tests/ui_e2e.rs` under a real headless display (`xvfb-run`) so
//! GTK4 GObject finalization, `Rc<RefCell<MediaState>>` drop verification, chat row caps,
//! stage widget caps, and slide pixbuf cache clearing are proven on real GTK4 widgets.

use crate::chat::{MAX_CHAT_ROWS, append_chat_row_capped, make_chat_bubble};
use crate::presentation::{clear_slide_pixbuf_cache, render_presentation_slide_texture};
use crate::presenter_window::PresenterWindow;
use crate::stage::rebuild_stage;
use crate::state::{LayoutMode, MediaState, RemoteTileData};
use conflux_core::{PresentationSlide, SlideImageBytes};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, ListBox, MenuButton, Orientation,
    Overlay, Picture,
};
use std::cell::RefCell;
use std::rc::Rc;

fn pump_glib_events(iterations: usize) {
    let ctx = glib::MainContext::default();
    for _ in 0..iterations {
        while ctx.iteration(false) {}
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn count_direct_children(widget: &impl IsA<gtk4::Widget>) -> usize {
    let mut n = 0usize;
    let mut cur = widget.first_child();
    while let Some(c) = cur {
        n += 1;
        cur = c.next_sibling();
    }
    n
}

fn count_descendant_widgets(root: &gtk4::Widget) -> usize {
    let mut total = 1usize;
    let mut cur = root.first_child();
    while let Some(c) = cur {
        total += count_descendant_widgets(&c);
        cur = c.next_sibling();
    }
    total
}

/// Runs all GTK4 memory-safety assertions inside a live `gtk4::Application::activate` callback.
pub fn run_gtk4_memory_safety_suite(app: &Application) {
    // 1. PresenterWindow Cycle A regression: Rc<PresenterWindow> + Rc<RefCell<MediaState>> MUST
    //    both drop to weak == None after `pw.destroy()` and dropping strong handles.
    {
        let main_win = ApplicationWindow::builder()
            .application(app)
            .title("MemSafetyMain")
            .build();
        let main_mic = Button::new();
        let main_cam = Button::new();
        let main_share = Button::new();
        let media = Rc::new(RefCell::new(MediaState::new_headless()));
        let media_weak = Rc::downgrade(&media);

        let stage_dummy = GtkBox::new(Orientation::Vertical, 0);
        let pw = PresenterWindow::new(
            Rc::clone(&media),
            main_win.clone(),
            &stage_dummy,
            main_mic,
            main_cam,
            main_share,
            || {},
        );
        let pw_weak = Rc::downgrade(&pw);
        let pw_win_weak = pw.window().downgrade();

        pw.destroy();
        drop(pw);
        drop(media);
        main_win.destroy();
        drop(main_win);
        pump_glib_events(12);

        assert!(
            pw_weak.upgrade().is_none(),
            "PresenterWindow leaked via GObject <-> Rc reference cycle!"
        );
        assert!(
            media_weak.upgrade().is_none(),
            "MediaState leaked via PresenterWindow button clicked closures!"
        );
        assert!(
            pw_win_weak.upgrade().is_none(),
            "PresenterWindow underlying gtk4::Window was not finalized!"
        );
    }

    // 2. Chat list cap regression (HIGH-6): appending 1,200 bubbles must keep ListBox at 500 rows.
    {
        let chat_list = ListBox::new();
        for i in 0..1_200 {
            let row = make_chat_bubble("Alice", &format!("Message #{i}"), "12:00", i % 2 == 0);
            append_chat_row_capped(&chat_list, &row, MAX_CHAT_ROWS);
        }
        let rows = count_direct_children(&chat_list);
        assert_eq!(
            rows, MAX_CHAT_ROWS,
            "chat_list must be strictly capped at MAX_CHAT_ROWS ({MAX_CHAT_ROWS}), got {rows}"
        );
    }

    // 3. Stage widget cap regression (MED-8): 200 audio-only participants in Gallery AND SideBySide
    //    must keep widget counts bounded via the "+N others" overflow card/chip.
    {
        let stage_box = GtkBox::new(Orientation::Vertical, 0);
        let stage_weak = stage_box.downgrade();
        let video_pic = Picture::new();
        let local_pip = Overlay::new();
        let layout_btn = MenuButton::new();
        let media = Rc::new(RefCell::new(MediaState::new_headless()));
        let media_weak = Rc::downgrade(&media);
        {
            let mut m = media.borrow_mut();
            m.roster_participants = (0..200)
                .map(|i| (format!("u-{i}"), format!("Attendee {i}")))
                .collect();
            m.layout_mode = LayoutMode::Gallery;
        }
        rebuild_stage(&stage_box, &video_pic, &local_pip, &media, &layout_btn);
        let gallery_grid = stage_box.first_child().expect("gallery grid");
        let gallery_cells = count_direct_children(&gallery_grid);
        assert!(
            gallery_cells <= 16,
            "Audio-only Gallery must cap rendered avatar tiles at <= 16, got {gallery_cells}"
        );

        // Now add 1 video tile and switch to SideBySide with 200 audio-only attendees.
        {
            let mut m = media.borrow_mut();
            let px = glib::Bytes::from_owned(vec![0xFFu8; 4 * 4 * 4]);
            let tex = gdk::MemoryTexture::new(4, 4, gdk::MemoryFormat::R8g8b8a8, &px, 16);
            m.remote_tiles.push(RemoteTileData {
                ssrc: 1001,
                mid: Some("v0".into()),
                label: "Speaker".into(),
                paintable: tex.upcast(),
            });
            m.layout_mode = LayoutMode::SideBySide;
        }
        rebuild_stage(&stage_box, &video_pic, &local_pip, &media, &layout_btn);
        let sbs_widgets = count_descendant_widgets(&stage_box.clone().upcast::<gtk4::Widget>());
        assert!(
            sbs_widgets < 120,
            "SideBySide stage with 200 attendees created unbounded widgets ({sbs_widgets})"
        );
        // Verify weak-ref tile/pager/zoom closures allow stage_box & MediaState to drop cleanly
        // even without clearing stage_box first (no GObject <-> Rc reference cycle!).
        drop(stage_box);
        drop(video_pic);
        drop(local_pip);
        drop(layout_btn);
        drop(media);
        pump_glib_events(12);
        assert!(
            stage_weak.upgrade().is_none(),
            "stage_box leaked via strong GObject closure cycle!"
        );
        assert!(
            media_weak.upgrade().is_none(),
            "MediaState leaked via stage tile/pager closures!"
        );
    }

    // 4. Presentation slide Pixbuf cache clear regression (HIGH-5).
    {
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"100\"><rect width=\"200\" height=\"100\" fill=\"#225588\"/></svg>";
        let slide = PresentationSlide {
            presentation_id: "p-mem".into(),
            page_id: "page-1".into(),
            presentation_name: "MemDeck".into(),
            page_num: 1,
            total_pages: 1,
            image_url: None,
            image_bytes: Some(SlideImageBytes::new(svg.to_vec())),
            width: 200.0,
            height: 100.0,
            annotations: Vec::new(),
        };
        let tex = render_presentation_slide_texture(&slide);
        assert!(tex.is_some(), "Slide SVG should render to GDK texture");
        assert!(
            crate::presentation::has_cached_slide_pixbuf(),
            "Slide Pixbuf cache should be populated after render"
        );
        clear_slide_pixbuf_cache();
        assert!(
            !crate::presentation::has_cached_slide_pixbuf(),
            "clear_slide_pixbuf_cache() must release cached Pixbuf & Arc<[u8]>"
        );
    }

    // 5. popout_window <-> Rc<RefCell<MediaState>> reference-cycle regression (LK-12).
    {
        let stage_box = GtkBox::new(Orientation::Vertical, 0);
        let video_pic = Picture::new();
        let local_pip = Overlay::new();
        let layout_btn = MenuButton::new();
        let popout_chk = gtk4::CheckButton::new();
        let media = Rc::new(RefCell::new(MediaState::new_headless()));
        let media_weak = Rc::downgrade(&media);
        {
            let mut m = media.borrow_mut();
            m.stage_content_active = true;
            m.screen_popped_out = true;
        }
        crate::stage::sync_popout_window(
            &stage_box,
            &video_pic,
            &local_pip,
            &media,
            &layout_btn,
            &popout_chk,
        );
        let pop_weak = media
            .borrow()
            .popout_window
            .as_ref()
            .expect("popout window should be created")
            .downgrade();
        // Drop MediaState without manually clearing popout_window — if popout_window's
        // close-request closure holds a strong Rc<RefCell<MediaState>>, a permanent cycle leaks both!
        drop(media);
        pump_glib_events(20);
        assert!(
            media_weak.upgrade().is_none(),
            "LK-12: popout_window close-request closure created strong Rc cycle leaking MediaState!"
        );
        assert!(
            pop_weak.upgrade().is_none(),
            "LK-12: MediaState drop must destroy popout_window cleanly!"
        );
    }

    tracing::info!("GTK4 UI memory-safety & reference-cycle regression suite PASSED!");
}
