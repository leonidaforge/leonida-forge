//! Windows that open on their own, next to the explorer.

pub mod animation;
mod animation_picker;
pub mod binary;
mod bones;
mod dictionary;
mod image;
pub mod metadata;
mod model;
mod playback_panel;
mod pose;
mod pose_panel;
mod renderer_demo;
pub mod text;
pub mod texture;
mod viewport;

pub use animation_picker::AnimationPicker;
pub use binary::BinaryInspector;
pub use bones::{BonePanel, BoneRow};
pub use dictionary::DictionaryViewer;
pub use image::ImageViewer;
pub use model::ModelViewer;
pub use playback_panel::PlaybackPanel;
pub use pose::{PoseDisplay, PoseFrame};
pub use renderer_demo::RendererDemo;
