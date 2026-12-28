//! Meeting Links & Protocol Guide page displayed inside Settings -> Meeting Links.

use crate::i18n::tr;
use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Label, Orientation};

pub(crate) fn build_help_page() -> GtkBox {
    let help_page = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .margin_top(20)
        .margin_bottom(20)
        .margin_start(24)
        .margin_end(24)
        .build();
    help_page.append(
        &Label::builder()
            .label(tr("help.heading"))
            .css_classes(["title-4"])
            .xalign(0.0)
            .build(),
    );
    help_page.append(
        &Label::builder()
            .label(tr("help.subtitle"))
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .margin_bottom(4)
            .build(),
    );
    let protocol_guides: [(&str, &str, &str); 6] = [
        (
            "BigBlueButton (3.0 & 4.0)",
            "https://bbb.example.com/b/abc-123-xyz",
            "Copy the room invite link from Greenlight (or the /rooms/.../join link in your calendar). Access codes and waiting rooms are handled automatically.",
        ),
        (
            "Jitsi Meet",
            "https://meet.jit.si/my-team-room",
            "Paste any Jitsi room URL from your browser or calendar invite (or jitsi://host/room). Append #e2ee if the room requires an end-to-end encryption key.",
        ),
        (
            "MatrixRTC / Element Call",
            "https://call.element.io/#?roomId=!room:example.org",
            "Click Share Link inside Element Call or copy the matrix://homeserver/room link. E2EE links are detected automatically.",
        ),
        (
            "Cisco Meeting Server (Web Bridge 3)",
            "https://cms.example.com/en-US/meeting/123456",
            "Copy either the /invited.sf?id=...&secret=... link or the /meeting/<id> link from your invite. If a passcode is required and not in the URL, Conflux prompts you automatically.",
        ),
        (
            "Skype for Business Server 2019",
            "https://meet.company.com/organizer/MEETINGID",
            "Right-click \"Join Skype Meeting\" in your email or calendar invite and choose Copy Link (sfb:// and lync15: links work too).",
        ),
        (
            "LiveKit Meet",
            "wss://livekit.example.com/rtc?access_token=<jwt>",
            "Paste a LiveKit wss://.../rtc?access_token=... or livekit://host/room?token=... join link with an access token.",
        ),
    ];
    for (product, example_url, how_to) in protocol_guides {
        let card = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .css_classes(["help-protocol-card"])
            .build();
        card.append(
            &Label::builder()
                .label(product)
                .xalign(0.0)
                .css_classes(["heading"])
                .build(),
        );
        card.append(
            &Label::builder()
                .label(example_url)
                .xalign(0.0)
                .selectable(true)
                .wrap(true)
                .css_classes(["help-example-url"])
                .build(),
        );
        card.append(
            &Label::builder()
                .label(how_to)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label", "chat-time"])
                .build(),
        );
        help_page.append(&card);
    }
    help_page
}
