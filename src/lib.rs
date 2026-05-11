use evdev::{AbsoluteAxisCode, Device, EventSummary, PropType};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EdgeSwipeError {
    #[error("trackpad not found")]
    TrackpadNotFound,

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("config parse error: {0}")]
    ConfigParse(#[from] toml::de::Error),

    #[error("missing ABS_MT_POSITION_X or ABS_MT_POSITION_Y axis")]
    MissingMtAxis,

    #[error("invalid gesture: fingers must be between 1 and 4")]
    InvalidFingerCount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    In,
    Out,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub global: GlobalConfig,

    #[serde(default)]
    pub gesture: Vec<GestureConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GlobalConfig {
    #[serde(default = "default_edge_threshold_percent")]
    pub edge_threshold_percent: i32,

    #[serde(default = "default_min_distance_px")]
    pub min_distance_px: i32,

    #[serde(default = "default_time_threshold_ms")]
    pub time_threshold_ms: u64,

    #[serde(default = "default_cooldown_ms")]
    pub cooldown_ms: u64,
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            edge_threshold_percent: default_edge_threshold_percent(),
            min_distance_px: default_min_distance_px(),
            time_threshold_ms: default_time_threshold_ms(),
            cooldown_ms: default_cooldown_ms(),
        }
    }
}

fn default_edge_threshold_percent() -> i32 {
    10
}

fn default_min_distance_px() -> i32 {
    80
}

fn default_time_threshold_ms() -> u64 {
    300
}

fn default_cooldown_ms() -> u64 {
    500
}

#[derive(Debug, Clone, Deserialize)]
pub struct GestureConfig {
    pub edge: Edge,
    pub direction: Direction,
    pub fingers: usize,

    /// Optional command to run when this gesture is detected.
    pub command: Option<String>,

    /// Command args. Ignored if command is absent.
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GestureKey {
    pub edge: Edge,
    pub direction: Direction,
    pub fingers: usize,
}

#[derive(Debug, Clone)]
pub struct GestureEvent {
    pub edge: Edge,
    pub direction: Direction,
    pub fingers: usize,
}

#[derive(Debug, Clone)]
struct FingerState {
    entry_time: Instant,
    start_x: i32,
    start_y: i32,
    x: i32,
    y: i32,
}

#[derive(Debug, Clone)]
struct AxisInfo {
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
}

pub struct EdgeSwipeDetector {
    config: Config,
    axis: AxisInfo,
    active_fingers: HashMap<i32, FingerState>,
    current_slot: i32,
    last_fired: HashMap<GestureKey, Instant>,
    gesture_active: Option<GestureKey>,
}

impl Config {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, EdgeSwipeError> {
        let raw = fs::read_to_string(path)?;
        let config: Config = toml::from_str(&raw)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), EdgeSwipeError> {
        for gesture in &self.gesture {
            if !(1..=4).contains(&gesture.fingers) {
                return Err(EdgeSwipeError::InvalidFingerCount);
            }
        }
        Ok(())
    }

    fn gesture_for(&self, key: &GestureKey) -> Option<&GestureConfig> {
        self.gesture.iter().find(|g| {
            g.edge == key.edge && g.direction == key.direction && g.fingers == key.fingers
        })
    }
}

impl EdgeSwipeDetector {
    pub fn new(config: Config, device: &Device) -> Result<Self, EdgeSwipeError> {
        config.validate()?;
        let axis = read_axis_info(device)?;

        Ok(Self {
            config,
            axis,
            active_fingers: HashMap::new(),
            current_slot: 0,
            last_fired: HashMap::new(),
            gesture_active: None,
        })
    }

    /// Feed one evdev event into the detector.
    ///
    /// Returns Some(GestureEvent) exactly when a configured gesture fires.
    pub fn handle_event(&mut self, event: evdev::InputEvent) -> Option<GestureEvent> {
        let EventSummary::AbsoluteAxis(_, code, value) = event.destructure() else {
            return None;
        };

        match code {
            AbsoluteAxisCode::ABS_MT_SLOT => {
                self.current_slot = value;
                None
            }

            AbsoluteAxisCode::ABS_MT_TRACKING_ID => {
                if value == -1 {
                    self.active_fingers.remove(&self.current_slot);
                    if self.active_fingers.is_empty() {
                        self.gesture_active = None;
                    }
                }
                None
            }

            AbsoluteAxisCode::ABS_MT_POSITION_X => {
                self.ensure_finger(value, None);
                if let Some(finger) = self.active_fingers.get_mut(&self.current_slot) {
                    finger.x = value;
                }
                self.check_gestures()
            }

            AbsoluteAxisCode::ABS_MT_POSITION_Y => {
                self.ensure_finger(0, Some(value));
                if let Some(finger) = self.active_fingers.get_mut(&self.current_slot) {
                    finger.y = value;
                }
                self.check_gestures()
            }

            _ => None,
        }
    }

    fn ensure_finger(&mut self, x_value: i32, y_value: Option<i32>) {
        if self.active_fingers.contains_key(&self.current_slot) {
            return;
        }

        let x = x_value;
        let y = y_value.unwrap_or(0);

        self.active_fingers.insert(
            self.current_slot,
            FingerState {
                entry_time: Instant::now(),
                start_x: x,
                start_y: y,
                x,
                y,
            },
        );
    }

    fn check_gestures(&mut self) -> Option<GestureEvent> {
        if self.active_fingers.is_empty() || self.active_fingers.len() > 4 {
            return None;
        }

        let fingers = self.active_fingers.len();
        let now = Instant::now();

        for gesture in &self.config.gesture {
            if gesture.fingers != fingers {
                continue;
            }

            let key = GestureKey {
                edge: gesture.edge,
                direction: gesture.direction,
                fingers: gesture.fingers,
            };

            if self.gesture_active.as_ref() == Some(&key) {
                continue;
            }

            if let Some(last) = self.last_fired.get(&key)
                && now.duration_since(*last) < Duration::from_millis(self.config.global.cooldown_ms)
            {
                continue;
            }

            if self.matches_gesture(gesture) {
                self.last_fired.insert(key.clone(), now);
                self.gesture_active = Some(key.clone());

                return Some(GestureEvent {
                    edge: key.edge,
                    direction: key.direction,
                    fingers: key.fingers,
                });
            }
        }

        None
    }

    fn matches_gesture(&self, gesture: &GestureConfig) -> bool {
        if self.active_fingers.len() != gesture.fingers {
            return false;
        }

        if !self.fingers_landed_close_enough() {
            return false;
        }

        match gesture.direction {
            Direction::In => self.matches_swipe_in(gesture.edge),
            Direction::Out => self.matches_swipe_out(gesture.edge),
        }
    }

    fn fingers_landed_close_enough(&self) -> bool {
        let mut times: Vec<Instant> = self.active_fingers.values().map(|f| f.entry_time).collect();
        times.sort();

        match (times.first(), times.last()) {
            (Some(first), Some(last)) => {
                last.duration_since(*first)
                    <= Duration::from_millis(self.config.global.time_threshold_ms)
            }
            _ => false,
        }
    }

    fn matches_swipe_in(&self, edge: Edge) -> bool {
        let min_distance = self.config.global.min_distance_px;

        self.active_fingers.values().all(|f| {
            self.started_in_edge(f, edge)
                && match edge {
                    Edge::Left => f.x - f.start_x >= min_distance,
                    Edge::Right => f.start_x - f.x >= min_distance,
                    Edge::Top => f.y - f.start_y >= min_distance,
                    Edge::Bottom => f.start_y - f.y >= min_distance,
                }
        })
    }

    fn matches_swipe_out(&self, edge: Edge) -> bool {
        let min_distance = self.config.global.min_distance_px;

        self.active_fingers.values().all(|f| {
            !self.started_in_edge(f, edge)
                && self.currently_in_edge(f, edge)
                && match edge {
                    Edge::Left => f.start_x - f.x >= min_distance,
                    Edge::Right => f.x - f.start_x >= min_distance,
                    Edge::Top => f.start_y - f.y >= min_distance,
                    Edge::Bottom => f.y - f.start_y >= min_distance,
                }
        })
    }

    fn started_in_edge(&self, f: &FingerState, edge: Edge) -> bool {
        self.point_in_edge(f.start_x, f.start_y, edge)
    }

    fn currently_in_edge(&self, f: &FingerState, edge: Edge) -> bool {
        self.point_in_edge(f.x, f.y, edge)
    }

    fn point_in_edge(&self, x: i32, y: i32, edge: Edge) -> bool {
        let percent = self.config.global.edge_threshold_percent;
        let width = self.axis.max_x - self.axis.min_x;
        let height = self.axis.max_y - self.axis.min_y;

        let x_band = width * percent / 100;
        let y_band = height * percent / 100;

        match edge {
            Edge::Left => x <= self.axis.min_x + x_band,
            Edge::Right => x >= self.axis.max_x - x_band,
            Edge::Top => y <= self.axis.min_y + y_band,
            Edge::Bottom => y >= self.axis.max_y - y_band,
        }
    }

    pub fn dispatch_command(&self, event: &GestureEvent) {
        let key = GestureKey {
            edge: event.edge,
            direction: event.direction,
            fingers: event.fingers,
        };

        let Some(gesture) = self.config.gesture_for(&key) else {
            return;
        };

        let Some(command) = &gesture.command else {
            return;
        };

        let _ = Command::new(command).args(&gesture.args).spawn();
    }
}

pub fn run_with_config_file(
    config_path: impl AsRef<Path>,
    mut on_event: impl FnMut(GestureEvent),
) -> Result<(), EdgeSwipeError> {
    let config = Config::from_file(config_path)?;
    let mut device = find_trackpad().ok_or(EdgeSwipeError::TrackpadNotFound)?;
    let mut detector = EdgeSwipeDetector::new(config, &device)?;

    loop {
        for event in device.fetch_events()? {
            if let Some(gesture_event) = detector.handle_event(event) {
                detector.dispatch_command(&gesture_event);
                on_event(gesture_event);
            }
        }
    }
}

pub fn find_trackpad() -> Option<Device> {
    fs::read_dir("/dev/input")
        .ok()?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            Device::open(&path).ok()
        })
        .find(|device| {
            let props = device.properties();
            let abs_axes = device.supported_absolute_axes();

            let is_pointer =
                props.contains(PropType::POINTER) || props.contains(PropType::BUTTONPAD);
            let has_mt_x =
                abs_axes.is_some_and(|a| a.contains(AbsoluteAxisCode::ABS_MT_POSITION_X));
            let has_mt_y =
                abs_axes.is_some_and(|a| a.contains(AbsoluteAxisCode::ABS_MT_POSITION_Y));

            is_pointer && has_mt_x && has_mt_y
        })
}

fn read_axis_info(device: &Device) -> Result<AxisInfo, EdgeSwipeError> {
    let abs = device
        .get_abs_state()
        .map_err(|_| EdgeSwipeError::MissingMtAxis)?;

    let x = abs
        .get(AbsoluteAxisCode::ABS_MT_POSITION_X.0 as usize)
        .ok_or(EdgeSwipeError::MissingMtAxis)?;
    let y = abs
        .get(AbsoluteAxisCode::ABS_MT_POSITION_Y.0 as usize)
        .ok_or(EdgeSwipeError::MissingMtAxis)?;

    Ok(AxisInfo {
        min_x: x.minimum,
        max_x: x.maximum,
        min_y: y.minimum,
        max_y: y.maximum,
    })
}
