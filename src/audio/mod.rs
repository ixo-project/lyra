pub mod ducking;
pub mod hls;
pub mod local_file;
pub mod player;
pub mod stream;

pub use ducking::{AutoDuckConfig, AutoDuckController, DuckTriggerMode};
pub use hls::HlsSegment;
pub use player::{AudioCommand, AudioEngine, AudioEvent};
