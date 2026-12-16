use std::time::{Duration, Instant};

use crate::win32::VirtualScreenRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveScreen {
    Pc,
    LeftPhone,
    RightPhone,
}

impl ActiveScreen {
    pub fn label(self) -> &'static str {
        match self {
            ActiveScreen::Pc => "PC",
            ActiveScreen::LeftPhone => "LEFT_PHONE (OPPO)",
            ActiveScreen::RightPhone => "RIGHT_PHONE (Xiaomi)",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PhoneDisplay {
    pub connected: bool,
    pub width: i32,
    pub height: i32,
}

impl Default for PhoneDisplay {
    fn default() -> Self {
        Self {
            connected: false,
            width: 1080,
            height: 2400,
        }
    }
}

#[derive(Debug, Clone)]
pub enum TopologyTransition {
    None,
    EnteredPhone {
        target: ActiveScreen,
        phone_x: i32,
        phone_y: i32,
        anchor_x: i32,
        anchor_y: i32,
    },
    ReturnedToPc {
        from: ActiveScreen,
        pc_x: i32,
        pc_y: i32,
    },
    MovedOnPhone {
        target: ActiveScreen,
        phone_x: i32,
        phone_y: i32,
    },
}

pub struct TopologyStateMachine {
    pub active: ActiveScreen,
    pub pc_rect: VirtualScreenRect,
    pub left_phone: PhoneDisplay,
    pub right_phone: PhoneDisplay,
    pub vx: f64,
    pub vy: f64,
    pub sensitivity: f64,
    pub edge_resistance: f64,
    pub cooldown: Duration,
    pub last_switch: Instant,
}

impl TopologyStateMachine {
    pub fn new(pc_rect: VirtualScreenRect) -> Self {
        Self {
            active: ActiveScreen::Pc,
            pc_rect,
            left_phone: PhoneDisplay::default(),
            right_phone: PhoneDisplay::default(),
            vx: 0.0,
            vy: 0.0,
            sensitivity: 1.0,
            edge_resistance: 8.0,
            cooldown: Duration::from_millis(160),
            last_switch: Instant::now() - Duration::from_secs(1),
        }
    }

    pub fn anchor_point(&self) -> (i32, i32) {
        (
            self.pc_rect.left + self.pc_rect.width / 2,
            self.pc_rect.top + self.pc_rect.height / 2,
        )
    }

    fn map_y_pc_to_phone(&self, pc_y: i32, phone_h: i32) -> f64 {
        let ratio = ((pc_y - self.pc_rect.top) as f64 / self.pc_rect.height.max(1) as f64)
            .clamp(0.0, 1.0);
        ratio * (phone_h - 1).max(1) as f64
    }

    fn map_y_phone_to_pc(&self, phone_y: f64, phone_h: i32) -> i32 {
        let ratio = (phone_y / (phone_h - 1).max(1) as f64).clamp(0.0, 1.0);
        self.pc_rect.top + (ratio * (self.pc_rect.height - 1).max(1) as f64) as i32
    }

    /// Processes a hardware mouse movement.
    /// On PC: `x, y` are absolute desktop coordinates and `dx, dy` are delta from previous pos.
    /// On Phone: `dx, dy` are deltas from the locked PC anchor point.
    pub fn on_mouse_move(&mut self, abs_x: i32, abs_y: i32, dx: i32, dy: i32) -> TopologyTransition {
        let now = Instant::now();
        let can_switch = now.duration_since(self.last_switch) >= self.cooldown;

        match self.active {
            ActiveScreen::Pc => {
                if !can_switch {
                    return TopologyTransition::None;
                }
                // Left edge crossing -> LeftPhone
                if self.left_phone.connected && abs_x <= self.pc_rect.left + 1 && dx < 0 {
                    let py = self.map_y_pc_to_phone(abs_y, self.left_phone.height);
                    let px = (self.left_phone.width - 2).max(0) as f64;
                    self.active = ActiveScreen::LeftPhone;
                    self.vx = px;
                    self.vy = py;
                    self.last_switch = now;
                    let (ax, ay) = self.anchor_point();
                    return TopologyTransition::EnteredPhone {
                        target: ActiveScreen::LeftPhone,
                        phone_x: px as i32,
                        phone_y: py as i32,
                        anchor_x: ax,
                        anchor_y: ay,
                    };
                }
                // Right edge crossing -> RightPhone
                if self.right_phone.connected && abs_x >= self.pc_rect.right() - 2 && dx > 0 {
                    let py = self.map_y_pc_to_phone(abs_y, self.right_phone.height);
                    let px = 1.0;
                    self.active = ActiveScreen::RightPhone;
                    self.vx = px;
                    self.vy = py;
                    self.last_switch = now;
                    let (ax, ay) = self.anchor_point();
                    return TopologyTransition::EnteredPhone {
                        target: ActiveScreen::RightPhone,
                        phone_x: px as i32,
                        phone_y: py as i32,
                        anchor_x: ax,
                        anchor_y: ay,
                    };
                }
                TopologyTransition::None
            }
            ActiveScreen::LeftPhone => {
                self.vx += dx as f64 * self.sensitivity;
                self.vy = (self.vy + dy as f64 * self.sensitivity)
                    .clamp(0.0, (self.left_phone.height - 1).max(0) as f64);

                if can_switch && self.vx >= (self.left_phone.width as f64 + self.edge_resistance) {
                    let pc_y = self.map_y_phone_to_pc(self.vy, self.left_phone.height);
                    self.active = ActiveScreen::Pc;
                    self.last_switch = now;
                    return TopologyTransition::ReturnedToPc {
                        from: ActiveScreen::LeftPhone,
                        pc_x: self.pc_rect.left + 10,
                        pc_y,
                    };
                }
                self.vx = self.vx.clamp(0.0, (self.left_phone.width - 1).max(0) as f64);
                TopologyTransition::MovedOnPhone {
                    target: ActiveScreen::LeftPhone,
                    phone_x: self.vx as i32,
                    phone_y: self.vy as i32,
                }
            }
            ActiveScreen::RightPhone => {
                self.vx += dx as f64 * self.sensitivity;
                self.vy = (self.vy + dy as f64 * self.sensitivity)
                    .clamp(0.0, (self.right_phone.height - 1).max(0) as f64);

                if can_switch && self.vx <= -self.edge_resistance {
                    let pc_y = self.map_y_phone_to_pc(self.vy, self.right_phone.height);
                    self.active = ActiveScreen::Pc;
                    self.last_switch = now;
                    return TopologyTransition::ReturnedToPc {
                        from: ActiveScreen::RightPhone,
                        pc_x: self.pc_rect.right() - 12,
                        pc_y,
                    };
                }
                self.vx = self.vx.clamp(0.0, (self.right_phone.width - 1).max(0) as f64);
                TopologyTransition::MovedOnPhone {
                    target: ActiveScreen::RightPhone,
                    phone_x: self.vx as i32,
                    phone_y: self.vy as i32,
                }
            }
        }
    }

    pub fn force_return_to_pc(&mut self) -> Option<TopologyTransition> {
        if self.active == ActiveScreen::Pc {
            return None;
        }
        let from = self.active;
        self.active = ActiveScreen::Pc;
        self.last_switch = Instant::now();
        let (ax, ay) = self.anchor_point();
        Some(TopologyTransition::ReturnedToPc {
            from,
            pc_x: ax,
            pc_y: ay,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_topo() -> TopologyStateMachine {
        let mut t = TopologyStateMachine::new(VirtualScreenRect {
            left: 0,
            top: 0,
            width: 3755,
            height: 1152,
        });
        t.left_phone = PhoneDisplay { connected: true, width: 1080, height: 2400 };
        t.right_phone = PhoneDisplay { connected: true, width: 1440, height: 3200 };
        t.cooldown = Duration::from_millis(0);
        t
    }

    #[test]
    fn test_left_edge_crossing_and_return() {
        let mut t = make_topo();
        // Move to left edge of PC -> enters LeftPhone
        match t.on_mouse_move(0, 576, -5, 0) {
            TopologyTransition::EnteredPhone { target, phone_x, phone_y, .. } => {
                assert_eq!(target, ActiveScreen::LeftPhone);
                assert_eq!(phone_x, 1078);
                assert!((phone_y - 1200).abs() <= 2);
            }
            other => panic!("Expected EnteredPhone, got {:?}", other),
        }
        // Move right past LeftPhone right edge + resistance -> returns to PC
        match t.on_mouse_move(0, 0, 20, 0) {
            TopologyTransition::ReturnedToPc { from, pc_x, .. } => {
                assert_eq!(from, ActiveScreen::LeftPhone);
                assert_eq!(pc_x, 10);
            }
            other => panic!("Expected ReturnedToPc, got {:?}", other),
        }
    }

    #[test]
    fn test_right_edge_crossing_and_return() {
        let mut t = make_topo();
        match t.on_mouse_move(3754, 576, 5, 0) {
            TopologyTransition::EnteredPhone { target, phone_x, phone_y, .. } => {
                assert_eq!(target, ActiveScreen::RightPhone);
                assert_eq!(phone_x, 1);
                assert!((phone_y - 1600).abs() <= 2);
            }
            other => panic!("Expected EnteredPhone, got {:?}", other),
        }
        match t.on_mouse_move(0, 0, -20, 0) {
            TopologyTransition::ReturnedToPc { from, pc_x, .. } => {
                assert_eq!(from, ActiveScreen::RightPhone);
                assert_eq!(pc_x, 3755 - 12);
            }
            other => panic!("Expected ReturnedToPc, got {:?}", other),
        }
    }

    #[test]
    fn test_force_return() {
        let mut t = make_topo();
        t.on_mouse_move(0, 100, -3, 0);
        assert_eq!(t.active, ActiveScreen::LeftPhone);
        assert!(t.force_return_to_pc().is_some());
        assert_eq!(t.active, ActiveScreen::Pc);
    }
}

