use crate::config::{Edge, EdgeConfig};
use std::time::{Duration, Instant};

const EDGE_TOLERANCE_PX: f64 = 2.0;

#[derive(Debug)]
pub struct EdgeDetector {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    cfg: EdgeConfig,
    locked: bool,
    allowed_edge: Option<Edge>,
    contact_start: Option<(Edge, Instant)>,
    entry_cooldown: Option<(Instant, Duration)>,
}

impl EdgeDetector {
    pub fn new(width: u32, height: u32, cfg: EdgeConfig) -> Self {
        let w = width.max(1) as f64;
        let h = height.max(1) as f64;
        Self {
            x: w / 2.0,
            y: h / 2.0,
            width: w,
            height: h,
            cfg,
            locked: false,
            allowed_edge: None,
            contact_start: None,
            entry_cooldown: None,
        }
    }

    pub fn update_config(&mut self, cfg: EdgeConfig) {
        self.cfg = cfg;
    }

    pub fn set_screen_size(&mut self, width: u32, height: u32) {
        self.width = width.max(1) as f64;
        self.height = height.max(1) as f64;
        self.x = self.x.clamp(0.0, self.width - 1.0);
        self.y = self.y.clamp(0.0, self.height - 1.0);
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            self.contact_start = None;
        }
    }

    pub fn set_allowed_edge(&mut self, edge: Option<Edge>) {
        self.allowed_edge = edge;
    }

    pub fn sync_position(&mut self, x: f64, y: f64) {
        self.x = x.clamp(0.0, self.width - 1.0);
        self.y = y.clamp(0.0, self.height - 1.0);
    }

    pub fn position(&self) -> (f64, f64) {
        (self.x, self.y)
    }

    pub fn current_ratio(&self, edge: Edge) -> f32 {
        match edge {
            Edge::Left | Edge::Right => {
                if self.height > 1.0 {
                    ((self.y / (self.height - 1.0)) as f32).clamp(0.0, 1.0)
                } else {
                    0.5
                }
            }
            Edge::Top | Edge::Bottom => {
                if self.width > 1.0 {
                    ((self.x / (self.width - 1.0)) as f32).clamp(0.0, 1.0)
                } else {
                    0.5
                }
            }
        }
    }

    pub fn place_at_entry(&mut self, from_edge: Edge, ratio: Option<f32>) {
        let margin_x = (self.cfg.entry_margin_px as f64).min((self.width - 1.0).max(0.0));
        let margin_y = (self.cfg.entry_margin_px as f64).min((self.height - 1.0).max(0.0));

        match from_edge {
            Edge::Right => {
                self.x = (self.width - 1.0 - margin_x).max(0.0);
                if let Some(r) = ratio {
                    self.y = (r as f64 * (self.height - 1.0)).clamp(0.0, self.height - 1.0);
                }
            }
            Edge::Left => {
                self.x = margin_x;
                if let Some(r) = ratio {
                    self.y = (r as f64 * (self.height - 1.0)).clamp(0.0, self.height - 1.0);
                }
            }
            Edge::Bottom => {
                self.y = (self.height - 1.0 - margin_y).max(0.0);
                if let Some(r) = ratio {
                    self.x = (r as f64 * (self.width - 1.0)).clamp(0.0, self.width - 1.0);
                }
            }
            Edge::Top => {
                self.y = margin_y;
                if let Some(r) = ratio {
                    self.x = (r as f64 * (self.width - 1.0)).clamp(0.0, self.width - 1.0);
                }
            }
        }

        self.contact_start = None;
        if self.cfg.entry_cooldown_ms > 0 {
            self.entry_cooldown = Some((
                Instant::now(),
                Duration::from_millis(self.cfg.entry_cooldown_ms as u64),
            ));
        } else {
            self.entry_cooldown = None;
        }
    }

    pub fn update(&mut self, dx: i32, dy: i32) -> Option<Edge> {
        self.x += dx as f64;
        self.y += dy as f64;

        if self.locked {
            self.x = self.x.clamp(0.0, self.width - 1.0);
            self.y = self.y.clamp(0.0, self.height - 1.0);
            return None;
        }

        let candidate = self.detect_candidate(dx, dy);
        self.apply_cooldown_and_delay(candidate, true, false)
    }

    /// `skip_delay` deve ser `true` quando o mesmo evento já passou por `update`
    /// e o delay de permanência já foi consumido: reaplicá-lo rearmaria o
    /// `contact_start` e engoliria o cruzamento.
    pub fn update_with_actual(
        &mut self,
        real_x: f64,
        real_y: f64,
        dx: i32,
        dy: i32,
        skip_delay: bool,
    ) -> Option<Edge> {
        self.x = real_x.clamp(0.0, self.width - 1.0);
        self.y = real_y.clamp(0.0, self.height - 1.0);

        if self.locked {
            return None;
        }

        let candidate = self.detect_candidate_actual(dx, dy);
        self.apply_cooldown_and_delay(candidate, false, skip_delay)
    }

    fn apply_cooldown_and_delay(
        &mut self,
        candidate: Option<Edge>,
        clamp_on_cooldown: bool,
        skip_delay: bool,
    ) -> Option<Edge> {
        if let Some((start, dur)) = self.entry_cooldown {
            if start.elapsed() < dur {
                if clamp_on_cooldown && candidate.is_some() {
                    self.x = self.x.clamp(1.0, (self.width - 2.0).max(1.0));
                    self.y = self.y.clamp(1.0, (self.height - 2.0).max(1.0));
                }
                self.contact_start = None;
                return None;
            }
            self.entry_cooldown = None;
        }

        let Some(edge) = candidate else {
            self.contact_start = None;
            return None;
        };

        if self.cfg.switch_delay_ms == 0 || skip_delay {
            self.contact_start = None;
            return Some(edge);
        }

        let delay = Duration::from_millis(self.cfg.switch_delay_ms as u64);
        match self.contact_start {
            Some((prev, started)) if prev == edge => {
                if started.elapsed() >= delay {
                    self.contact_start = None;
                    Some(edge)
                } else {
                    None
                }
            }
            _ => {
                self.contact_start = Some((edge, Instant::now()));
                None
            }
        }
    }

    fn detect_candidate_actual(&self, dx: i32, dy: i32) -> Option<Edge> {
        let dz = self.cfg.corner_deadzone_px as f64;
        let vel = self.cfg.velocity_threshold as i32;
        let allowed = |e: Edge| self.allowed_edge.map_or(true, |a| a == e);

        if self.x >= (self.width - 1.0 - EDGE_TOLERANCE_PX).max(0.0)
            && allowed(Edge::Right)
            && dx > 0
            && dx >= vel
            && self.y >= dz
            && self.y <= (self.height - dz)
        {
            return Some(Edge::Right);
        }

        if self.x <= EDGE_TOLERANCE_PX
            && allowed(Edge::Left)
            && dx < 0
            && (-dx) >= vel
            && self.y >= dz
            && self.y <= (self.height - dz)
        {
            return Some(Edge::Left);
        }

        if self.y >= (self.height - 1.0 - EDGE_TOLERANCE_PX).max(0.0)
            && allowed(Edge::Bottom)
            && dy > 0
            && dy >= vel
            && self.x >= dz
            && self.x <= (self.width - dz)
        {
            return Some(Edge::Bottom);
        }

        if self.y <= EDGE_TOLERANCE_PX
            && allowed(Edge::Top)
            && dy < 0
            && (-dy) >= vel
            && self.x >= dz
            && self.x <= (self.width - dz)
        {
            return Some(Edge::Top);
        }

        None
    }

    fn detect_candidate(&mut self, dx: i32, dy: i32) -> Option<Edge> {
        let dz = self.cfg.corner_deadzone_px as f64;
        let vel = self.cfg.velocity_threshold as i32;
        let allowed = |e: Edge| self.allowed_edge.map_or(true, |a| a == e);

        let mut hit = None;

        if self.x >= self.width {
            self.x = self.width - 1.0;
            if allowed(Edge::Right) && self.y >= dz && self.y <= (self.height - dz) && dx >= vel {
                hit = Some(Edge::Right);
            }
        } else if self.x < 0.0 {
            self.x = 0.0;
            if allowed(Edge::Left) && self.y >= dz && self.y <= (self.height - dz) && (-dx) >= vel {
                hit = Some(Edge::Left);
            }
        }

        if self.y >= self.height {
            self.y = self.height - 1.0;
            if allowed(Edge::Bottom) && self.x >= dz && self.x <= (self.width - dz) && dy >= vel {
                hit = Some(Edge::Bottom);
            }
        } else if self.y < 0.0 {
            self.y = 0.0;
            if allowed(Edge::Top) && self.x >= dz && self.x <= (self.width - dz) && (-dy) >= vel {
                hit = Some(Edge::Top);
            }
        }

        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immediate_edge_crossing_with_zero_delay() {
        let cfg = EdgeConfig {
            switch_delay_ms: 0,
            entry_cooldown_ms: 50,
            entry_margin_px: 15,
            corner_deadzone_px: 40,
            velocity_threshold: 0,
        };
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.set_allowed_edge(Some(Edge::Left));
        assert_eq!(det.update(-2000, 0), Some(Edge::Left));
    }

    #[test]
    fn corner_deadzone_blocks_crossing() {
        let cfg = EdgeConfig::default();
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.sync_position(10.0, 5.0);
        assert_eq!(det.update(-50, 0), None);
    }

    #[test]
    fn entry_cooldown_prevents_immediate_bounce_back() {
        let cfg = EdgeConfig {
            switch_delay_ms: 0,
            entry_cooldown_ms: 50,
            entry_margin_px: 15,
            corner_deadzone_px: 40,
            velocity_threshold: 0,
        };
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.place_at_entry(Edge::Left, Some(0.5));
        // Trying to bounce back immediately within 50ms should be suppressed
        assert_eq!(det.update(-100, 0), None);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(det.update(-100, 0), Some(Edge::Left));
    }

    #[test]
    fn zero_cooldown_allows_instant_reentry() {
        let cfg = EdgeConfig {
            switch_delay_ms: 0,
            entry_cooldown_ms: 0,
            entry_margin_px: 10,
            corner_deadzone_px: 40,
            velocity_threshold: 0,
        };
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.place_at_entry(Edge::Left, Some(0.5));
        assert_eq!(det.update(-50, 0), Some(Edge::Left));
    }

    #[test]
    fn actual_position_away_from_edge_blocks_crossing() {
        let cfg = EdgeConfig {
            switch_delay_ms: 0,
            entry_cooldown_ms: 0,
            entry_margin_px: 15,
            corner_deadzone_px: 40,
            velocity_threshold: 0,
        };
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.set_allowed_edge(Some(Edge::Left));
        assert_eq!(det.update_with_actual(150.0, 500.0, -500, 0, false), None);
        assert_eq!(det.position(), (150.0, 500.0));
    }

    #[test]
    fn actual_position_at_edge_triggers_only_in_outward_direction() {
        let cfg = EdgeConfig {
            switch_delay_ms: 0,
            entry_cooldown_ms: 0,
            entry_margin_px: 15,
            corner_deadzone_px: 40,
            velocity_threshold: 0,
        };
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.set_allowed_edge(Some(Edge::Left));
        assert_eq!(det.update_with_actual(1.0, 500.0, 1, 0, false), None);
        assert_eq!(
            det.update_with_actual(1.0, 500.0, -1, 0, false),
            Some(Edge::Left)
        );
    }

    #[test]
    fn actual_position_respects_deadzone_and_cooldown() {
        let cfg = EdgeConfig {
            switch_delay_ms: 0,
            entry_cooldown_ms: 50,
            entry_margin_px: 15,
            corner_deadzone_px: 40,
            velocity_threshold: 0,
        };
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.set_allowed_edge(Some(Edge::Left));
        assert_eq!(det.update_with_actual(0.0, 10.0, -10, 0, false), None);

        det.place_at_entry(Edge::Left, Some(0.5));
        assert_eq!(det.update_with_actual(0.0, 540.0, -10, 0, false), None);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            det.update_with_actual(0.0, 540.0, -10, 0, false),
            Some(Edge::Left)
        );
    }

    #[test]
    fn switch_delay_is_consumed_once_per_event() {
        let cfg = EdgeConfig {
            switch_delay_ms: 1,
            entry_cooldown_ms: 0,
            entry_margin_px: 15,
            corner_deadzone_px: 40,
            velocity_threshold: 0,
        };
        let mut det = EdgeDetector::new(1920, 1080, cfg);
        det.set_allowed_edge(Some(Edge::Left));
        det.sync_position(0.0, 540.0);

        assert_eq!(det.update(-5, 0), None);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(det.update(-5, 0), Some(Edge::Left));

        // `update` já consumiu o delay deste evento: a leitura de posição real
        // não pode rearmar o timer e devolver None (era o bug do cruzamento).
        assert_eq!(
            det.update_with_actual(0.5, 540.0, -5, 0, true),
            Some(Edge::Left)
        );
    }
}
