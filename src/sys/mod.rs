//! Host and system integrations: input devices, backlight, lid, keymaps, notifications,
//! process spawning, scheduling, and the event-loop watchdog.

pub mod accel;
pub mod brightness;
pub mod devices;
pub mod launch;
pub mod lid;
pub mod locale1;
pub mod notify;
pub mod power_key;
pub mod realtime;
pub mod shell_click;
pub mod watchdog;
