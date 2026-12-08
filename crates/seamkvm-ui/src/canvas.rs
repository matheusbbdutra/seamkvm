use gtk4::cairo;
use gtk4::prelude::*;
use seamkvm_core::config::Edge;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone)]
pub struct CanvasState {
    pub position: Edge,
    pub local_name: String,
    pub local_res: (u32, u32),
    pub peer_name: String,
    pub peer_res: (u32, u32),
    pub connected: bool,
    pub forwarding: bool,
    pub drag_offset: Option<(f64, f64)>,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            position: Edge::Left,
            local_name: "Este PC".into(),
            local_res: (1920, 1080),
            peer_name: "Peer".into(),
            peer_res: (1920, 1080),
            connected: false,
            forwarding: false,
            drag_offset: None,
        }
    }
}

pub fn build_canvas<F>(state: Rc<RefCell<CanvasState>>, on_snap: F) -> gtk4::DrawingArea
where
    F: Fn(Edge) + 'static,
{
    let area = gtk4::DrawingArea::new();
    area.set_content_height(180);
    area.set_hexpand(true);

    let draw_state = state.clone();
    area.set_draw_func(move |_area, cr, w, h| {
        let w = w as f64;
        let h = h as f64;
        let st = draw_state.borrow();

        let (lw, lh) = scaled_dims(st.local_res.0, st.local_res.1);
        let (pw, ph) = scaled_dims(st.peer_res.0, st.peer_res.1);
        let gap = 14.0;
        let cx = w / 2.0;
        let cy = h / 2.0;

        let (lx, ly, base_px, base_py) = match st.position {
            Edge::Left => (cx + gap / 2.0, cy - lh / 2.0, cx - pw - gap / 2.0, cy - ph / 2.0),
            Edge::Right => (cx - lw - gap / 2.0, cy - lh / 2.0, cx + gap / 2.0, cy - ph / 2.0),
            Edge::Top => (cx - lw / 2.0, cy + 4.0, cx - pw / 2.0, cy - ph - 4.0),
            Edge::Bottom => (cx - lw / 2.0, cy - lh - 4.0, cx - pw / 2.0, cy + 4.0),
        };

        let (px, py) = if let Some((dx, dy)) = st.drag_offset {
            (base_px + dx, base_py + dy)
        } else {
            (base_px, base_py)
        };

        // Linha luminosa da costura ativa
        draw_seam_line(cr, lx, ly, lw, lh, st.position, st.forwarding);

        draw_monitor(
            cr,
            lx,
            ly,
            lw,
            lh,
            &st.local_name,
            &format!("{}×{}", st.local_res.0, st.local_res.1),
            true,
            !st.forwarding,
        );
        draw_monitor(
            cr,
            px,
            py,
            pw,
            ph,
            &st.peer_name,
            &format!("{}×{}", st.peer_res.0, st.peer_res.1),
            st.connected,
            st.forwarding,
        );
    });

    let drag = gtk4::GestureDrag::new();
    {
        let st = state.clone();
        let area_c = area.clone();
        drag.connect_drag_update(move |_g, dx, dy| {
            st.borrow_mut().drag_offset = Some((dx, dy));
            area_c.queue_draw();
        });
    }
    {
        let st = state.clone();
        let area_c = area.clone();
        drag.connect_drag_end(move |_g, dx, dy| {
            let new_edge = {
                let mut s = st.borrow_mut();
                s.drag_offset = None;
                if dx.abs() < 12.0 && dy.abs() < 12.0 {
                    None
                } else if dx.abs() > dy.abs() {
                    Some(if dx < 0.0 { Edge::Left } else { Edge::Right })
                } else {
                    Some(if dy < 0.0 { Edge::Top } else { Edge::Bottom })
                }
            };
            if let Some(edge) = new_edge {
                st.borrow_mut().position = edge;
                on_snap(edge);
            }
            area_c.queue_draw();
        });
    }
    area.add_controller(drag);
    area
}

fn scaled_dims(w: u32, h: u32) -> (f64, f64) {
    let ratio = (w.max(1) as f64 / h.max(1) as f64).clamp(1.0, 2.4);
    let mh = 66.0;
    (mh * ratio, mh)
}

fn draw_seam_line(cr: &cairo::Context, lx: f64, ly: f64, lw: f64, lh: f64, pos: Edge, active: bool) {
    if active {
        cr.set_source_rgba(0.13, 0.83, 0.93, 0.95);
        cr.set_line_width(3.0);
    } else {
        cr.set_source_rgba(0.22, 0.74, 0.97, 0.65);
        cr.set_line_width(2.0);
    }
    match pos {
        Edge::Left => {
            cr.move_to(lx - 7.0, ly + 4.0);
            cr.line_to(lx - 7.0, ly + lh - 4.0);
        }
        Edge::Right => {
            cr.move_to(lx + lw + 7.0, ly + 4.0);
            cr.line_to(lx + lw + 7.0, ly + lh - 4.0);
        }
        Edge::Top => {
            cr.move_to(lx + 4.0, ly - 4.0);
            cr.line_to(lx + lw - 4.0, ly - 4.0);
        }
        Edge::Bottom => {
            cr.move_to(lx + 4.0, ly + lh + 4.0);
            cr.line_to(lx + lw - 4.0, ly + lh + 4.0);
        }
    }
    let _ = cr.stroke();
}

#[allow(clippy::too_many_arguments)]
fn draw_monitor(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    title: &str,
    subtitle: &str,
    online: bool,
    focused: bool,
) {
    rounded_rect(cr, x, y, w, h, 8.0);
    if focused {
        cr.set_source_rgba(0.22, 0.55, 0.95, 0.28);
    } else if online {
        cr.set_source_rgba(0.45, 0.50, 0.60, 0.20);
    } else {
        cr.set_source_rgba(0.35, 0.35, 0.40, 0.14);
    }
    let _ = cr.fill_preserve();

    if focused {
        cr.set_source_rgba(0.35, 0.75, 1.0, 0.95);
    } else if online {
        cr.set_source_rgba(0.60, 0.66, 0.76, 0.70);
    } else {
        cr.set_source_rgba(0.45, 0.48, 0.54, 0.45);
    }
    cr.set_line_width(1.6);
    let _ = cr.stroke();

    cr.set_source_rgba(0.95, 0.96, 0.98, 0.95);
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(11.0);
    cr.move_to(x + 10.0, y + h / 2.0 - 2.0);
    let _ = cr.show_text(title);

    cr.set_source_rgba(0.75, 0.78, 0.84, 0.80);
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    cr.set_font_size(9.5);
    cr.move_to(x + 10.0, y + h / 2.0 + 13.0);
    let _ = cr.show_text(subtitle);
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let d = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -90.0 * d, 0.0 * d);
    cr.arc(x + w - r, y + h - r, r, 0.0 * d, 90.0 * d);
    cr.arc(x + r, y + h - r, r, 90.0 * d, 180.0 * d);
    cr.arc(x + r, y + r, r, 180.0 * d, 270.0 * d);
    cr.close_path();
}
