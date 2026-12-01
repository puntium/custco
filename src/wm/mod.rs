//! Window-management policy, workspace layouts, geometry ownership, stacking, and interactive
//! moves/resizes.

mod arrange;
pub mod attention;
mod claim;
mod dialogs;
mod fit;
pub mod fullscreen;
pub mod geometry;
pub mod grabs;
pub mod identity;
pub mod layouts;
pub mod picker;
mod placement;
pub mod resize;
mod rules;
pub mod screen_memory;
pub mod scroll_move;
pub mod snap;
mod squeeze;
pub mod stack;
mod summon;
pub mod transition;
