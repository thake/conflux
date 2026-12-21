//! Read-only parser for BigBlueButton 3.0 `tldraw` v2 whiteboard annotation JSON records.
//!
//! Converts `pres_annotation_curr` shapes (`geo` rectangle/ellipse, `line`, `arrow`, `draw`,
//! `text`) into normalized `0.0..=1.0` slide coordinates so any frontend (GTK4 Cairo, CLI, etc.)
//! can render read-only whiteboard overlays without needing a JavaScript runtime.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum points retained per freehand `tldraw` polyline (uniformly decimated if exceeded).
pub const MAX_POLYLINE_POINTS: usize = 2_048;
/// Maximum UTF-8 byte length retained per `tldraw` text annotation.
pub const MAX_TEXT_BYTES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BbbColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BbbWhiteboardShapeKind {
    Line { x1: f64, y1: f64, x2: f64, y2: f64 },
    Rectangle { x: f64, y: f64, w: f64, h: f64 },
    Ellipse { cx: f64, cy: f64, rx: f64, ry: f64 },
    Polyline { points: Vec<(f64, f64)> },
    Text { x: f64, y: f64, text: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BbbWhiteboardShape {
    pub id: String,
    pub color: BbbColor,
    pub stroke_width: f64,
    pub kind: BbbWhiteboardShapeKind,
}

fn map_tldraw_color(name: &str) -> BbbColor {
    match name.to_ascii_lowercase().as_str() {
        "red" | "light-red" => BbbColor {
            r: 0.88,
            g: 0.19,
            b: 0.19,
            a: 1.0,
        },
        "blue" | "light-blue" => BbbColor {
            r: 0.16,
            g: 0.45,
            b: 0.90,
            a: 1.0,
        },
        "green" | "light-green" => BbbColor {
            r: 0.15,
            g: 0.65,
            b: 0.34,
            a: 1.0,
        },
        "orange" | "yellow" => BbbColor {
            r: 0.92,
            g: 0.56,
            b: 0.12,
            a: 1.0,
        },
        "violet" | "light-violet" => BbbColor {
            r: 0.56,
            g: 0.27,
            b: 0.84,
            a: 1.0,
        },
        "white" => BbbColor {
            r: 0.98,
            g: 0.98,
            b: 0.98,
            a: 1.0,
        },
        _ => BbbColor {
            r: 0.12,
            g: 0.12,
            b: 0.15,
            a: 1.0,
        },
    }
}

fn map_tldraw_size(size: &str) -> f64 {
    match size {
        "s" => 2.0,
        "l" => 5.0,
        "xl" => 8.0,
        _ => 3.5,
    }
}

/// Parses a single BBB 3.0 `pres_annotation_curr` `annotationInfo` JSON object into a
/// normalized [`BbbWhiteboardShape`].
pub fn parse_tldraw_annotation(
    id: &str,
    info: &Value,
    slide_w: f64,
    slide_h: f64,
) -> Option<BbbWhiteboardShape> {
    let sw = slide_w.max(1.0);
    let sh = slide_h.max(1.0);
    let shape_type = info.get("type").and_then(Value::as_str)?;
    let x = info.get("x").and_then(Value::as_f64).unwrap_or(0.0);
    let y = info.get("y").and_then(Value::as_f64).unwrap_or(0.0);
    let props = info.get("props")?;
    let color = map_tldraw_color(
        props
            .get("color")
            .and_then(Value::as_str)
            .unwrap_or("black"),
    );
    let stroke_width = map_tldraw_size(props.get("size").and_then(Value::as_str).unwrap_or("m"));

    let kind = match shape_type {
        "geo" => {
            let w = props.get("w").and_then(Value::as_f64).unwrap_or(0.0);
            let h = props.get("h").and_then(Value::as_f64).unwrap_or(0.0);
            let geo = props
                .get("geo")
                .and_then(Value::as_str)
                .unwrap_or("rectangle");
            if geo == "ellipse" || geo == "oval" {
                BbbWhiteboardShapeKind::Ellipse {
                    cx: (x + w * 0.5) / sw,
                    cy: (y + h * 0.5) / sh,
                    rx: (w * 0.5) / sw,
                    ry: (h * 0.5) / sh,
                }
            } else {
                BbbWhiteboardShapeKind::Rectangle {
                    x: x / sw,
                    y: y / sh,
                    w: w / sw,
                    h: h / sh,
                }
            }
        }
        "arrow" | "line" => {
            let sx = props
                .pointer("/start/x")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let sy = props
                .pointer("/start/y")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let ex = props
                .pointer("/end/x")
                .and_then(Value::as_f64)
                .unwrap_or(100.0);
            let ey = props
                .pointer("/end/y")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            BbbWhiteboardShapeKind::Line {
                x1: (x + sx) / sw,
                y1: (y + sy) / sh,
                x2: (x + ex) / sw,
                y2: (y + ey) / sh,
            }
        }
        "draw" => {
            let mut pts = Vec::new();
            if let Some(segments) = props.get("segments").and_then(Value::as_array) {
                for seg in segments {
                    if let Some(points) = seg.get("points").and_then(Value::as_array) {
                        for pt in points {
                            if let (Some(px), Some(py)) = (
                                pt.get("x").and_then(Value::as_f64),
                                pt.get("y").and_then(Value::as_f64),
                            ) {
                                pts.push(((x + px) / sw, (y + py) / sh));
                            }
                        }
                    }
                }
            }
            if pts.len() < 2 {
                return None;
            }
            if pts.len() > MAX_POLYLINE_POINTS {
                let len = pts.len();
                let mut decimated = Vec::with_capacity(MAX_POLYLINE_POINTS);
                for i in 0..MAX_POLYLINE_POINTS {
                    let src_idx = (i * (len - 1)) / (MAX_POLYLINE_POINTS - 1);
                    decimated.push(pts[src_idx]);
                }
                pts = decimated;
            }
            BbbWhiteboardShapeKind::Polyline { points: pts }
        }
        "text" => {
            let raw = props.get("text").and_then(Value::as_str)?;
            let text = if raw.len() > MAX_TEXT_BYTES {
                let mut end = MAX_TEXT_BYTES;
                while end > 0 && !raw.is_char_boundary(end) {
                    end -= 1;
                }
                raw[..end].to_string()
            } else {
                raw.to_string()
            };
            BbbWhiteboardShapeKind::Text {
                x: x / sw,
                y: y / sh,
                text,
            }
        }
        _ => return None,
    };

    Some(BbbWhiteboardShape {
        id: id.to_string(),
        color,
        stroke_width,
        kind,
    })
}

fn tldraw_color_name(c: BbbColor) -> &'static str {
    if c.r > 0.7 && c.g < 0.35 && c.b < 0.35 {
        "red"
    } else if c.b > 0.7 && c.r < 0.35 {
        "blue"
    } else if c.g > 0.5 && c.r < 0.35 {
        "green"
    } else if c.r > 0.7 && c.g > 0.45 && c.b < 0.35 {
        "orange"
    } else if c.r > 0.45 && c.b > 0.65 {
        "violet"
    } else if c.r > 0.9 && c.g > 0.9 && c.b > 0.9 {
        "white"
    } else {
        "black"
    }
}

fn tldraw_size_name(stroke_width: f64) -> &'static str {
    if stroke_width <= 2.5 {
        "s"
    } else if stroke_width >= 7.0 {
        "xl"
    } else if stroke_width >= 4.5 {
        "l"
    } else {
        "m"
    }
}

/// Encodes a normalized [`BbbWhiteboardShape`] into a BBB 3.0/4.0 `tldraw` v2 `annotationInfo`
/// JSON object ready for GraphQL `presAnnotationSubmit`.
pub fn encode_tldraw_annotation(shape: &BbbWhiteboardShape, slide_w: f64, slide_h: f64) -> Value {
    let sw = slide_w.max(1.0);
    let sh = slide_h.max(1.0);
    let color = tldraw_color_name(shape.color);
    let size = tldraw_size_name(shape.stroke_width);
    let id = if shape.id.starts_with("shape:") {
        shape.id.clone()
    } else {
        format!("shape:{}", shape.id)
    };
    match &shape.kind {
        BbbWhiteboardShapeKind::Polyline { points } => {
            let (min_x, min_y) = points
                .iter()
                .fold((f64::INFINITY, f64::INFINITY), |(mx, my), &(px, py)| {
                    (mx.min(px * sw), my.min(py * sh))
                });
            let ox = if min_x.is_finite() { min_x } else { 0.0 };
            let oy = if min_y.is_finite() { min_y } else { 0.0 };
            let rel_pts: Vec<Value> = points
                .iter()
                .map(|&(px, py)| {
                    serde_json::json!({
                        "x": (px * sw) - ox,
                        "y": (py * sh) - oy,
                        "z": 0.5
                    })
                })
                .collect();
            serde_json::json!({
                "id": id,
                "typeName": "shape",
                "type": "draw",
                "x": ox,
                "y": oy,
                "rotation": 0,
                "isLocked": false,
                "opacity": 1,
                "meta": {},
                "props": {
                    "color": color,
                    "fill": "none",
                    "dash": "draw",
                    "size": size,
                    "isComplete": true,
                    "isClosed": false,
                    "isPen": false,
                    "segments": [{
                        "type": "free",
                        "points": rel_pts
                    }]
                }
            })
        }
        BbbWhiteboardShapeKind::Line { x1, y1, x2, y2 } => {
            let ox = x1 * sw;
            let oy = y1 * sh;
            serde_json::json!({
                "id": id,
                "typeName": "shape",
                "type": "arrow",
                "x": ox,
                "y": oy,
                "rotation": 0,
                "isLocked": false,
                "opacity": 1,
                "meta": {},
                "props": {
                    "color": color,
                    "size": size,
                    "start": { "x": 0.0, "y": 0.0 },
                    "end": { "x": (x2 - x1) * sw, "y": (y2 - y1) * sh }
                }
            })
        }
        BbbWhiteboardShapeKind::Rectangle { x, y, w, h } => serde_json::json!({
            "id": id,
            "typeName": "shape",
            "type": "geo",
            "x": x * sw,
            "y": y * sh,
            "rotation": 0,
            "isLocked": false,
            "opacity": 1,
            "meta": {},
            "props": {
                "geo": "rectangle",
                "w": w * sw,
                "h": h * sh,
                "color": color,
                "fill": "none",
                "dash": "draw",
                "size": size
            }
        }),
        BbbWhiteboardShapeKind::Ellipse { cx, cy, rx, ry } => serde_json::json!({
            "id": id,
            "typeName": "shape",
            "type": "geo",
            "x": (cx - rx) * sw,
            "y": (cy - ry) * sh,
            "rotation": 0,
            "isLocked": false,
            "opacity": 1,
            "meta": {},
            "props": {
                "geo": "ellipse",
                "w": rx * 2.0 * sw,
                "h": ry * 2.0 * sh,
                "color": color,
                "fill": "none",
                "dash": "draw",
                "size": size
            }
        }),
        BbbWhiteboardShapeKind::Text { x, y, text } => serde_json::json!({
            "id": id,
            "typeName": "shape",
            "type": "text",
            "x": x * sw,
            "y": y * sh,
            "rotation": 0,
            "isLocked": false,
            "opacity": 1,
            "meta": {},
            "props": {
                "color": color,
                "size": size,
                "text": text
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_tldraw_geo_draw_line_and_text_shapes() {
        let rect = parse_tldraw_annotation(
            "s1",
            &json!({
                "type": "geo",
                "x": 100.0,
                "y": 50.0,
                "props": { "geo": "rectangle", "w": 200.0, "h": 100.0, "color": "red", "size": "l" }
            }),
            1000.0,
            500.0,
        )
        .unwrap();
        // Verify encode_tldraw_annotation round-trips back through parse_tldraw_annotation cleanly!
        let stroke = BbbWhiteboardShape {
            id: "shape:conflux-rt".into(),
            color: BbbColor {
                r: 0.88,
                g: 0.19,
                b: 0.19,
                a: 1.0,
            },
            stroke_width: 3.5,
            kind: BbbWhiteboardShapeKind::Polyline {
                points: vec![(0.1, 0.2), (0.3, 0.4), (0.5, 0.6)],
            },
        };
        let encoded = encode_tldraw_annotation(&stroke, 1000.0, 500.0);
        let decoded = parse_tldraw_annotation(&stroke.id, &encoded, 1000.0, 500.0)
            .expect("round-trip decode encoded draw shape");
        assert!(matches!(
            decoded.kind,
            BbbWhiteboardShapeKind::Polyline { ref points } if points.len() == 3
        ));
        assert_eq!(rect.stroke_width, 5.0);
        assert!(matches!(
            rect.kind,
            BbbWhiteboardShapeKind::Rectangle { x, y, w, h }
            if (x - 0.1).abs() < 1e-6 && (y - 0.1).abs() < 1e-6 && (w - 0.2).abs() < 1e-6 && (h - 0.2).abs() < 1e-6
        ));

        let draw = parse_tldraw_annotation(
            "s2",
            &json!({
                "type": "draw",
                "x": 10.0,
                "y": 20.0,
                "props": {
                    "color": "blue",
                    "segments": [{ "points": [{"x": 0.0, "y": 0.0}, {"x": 90.0, "y": 80.0}] }]
                }
            }),
            100.0,
            100.0,
        )
        .unwrap();
        assert!(matches!(
            draw.kind,
            BbbWhiteboardShapeKind::Polyline { ref points } if points.len() == 2
        ));

        let text = parse_tldraw_annotation(
            "s3",
            &json!({
                "type": "text",
                "x": 50.0,
                "y": 25.0,
                "props": { "text": "Key Point", "color": "green" }
            }),
            100.0,
            100.0,
        )
        .unwrap();
        assert!(matches!(
            text.kind,
            BbbWhiteboardShapeKind::Text { ref text, .. } if text == "Key Point"
        ));
    }
}
