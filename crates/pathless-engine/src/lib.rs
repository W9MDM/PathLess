//! PathLess analysis engine: ties terrain/clutter data, propagation models and
//! antenna patterns together into point-to-point link reports and area
//! coverage grids.

pub mod antennas;
pub mod clutter;
pub mod coax;
pub mod compare;
pub mod coverage;
pub mod dataset;
pub mod link;
pub mod lora;
pub mod planner;
pub mod project;
pub mod propagation;
pub mod render;
pub mod spots;
pub mod surface;

pub use pathless_data::{DataManager, Progress};
