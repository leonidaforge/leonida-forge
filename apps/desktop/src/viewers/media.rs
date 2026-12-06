//! Media windows: an audio player for ADAT banks and structure information for
//! every recognised media container.
//!
//! The container is read by `lforge_core::inspect`; an ADAT bank also goes to
//! `lforge-media`, which names the codec and decodes it on the player's worker.
//! Opaque fields stay hexadecimal and are labelled unknown, and a container
//! whose codec this build does not decode says so instead of pretending to play.
//! The payload is read on a background thread, bounded and cancellable; closing
//! the window cancels it and stops the device.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Context, Entity, Render, Task, Window, div, prelude::*, px, rgb};
use lforge_core::inspect::{self, Options, Report, Summary};
use lforge_core::resource::ResourcePath;
use lforge_media::Bank;

use super::media_audio::AudioPlayer;
use crate::explorer::Explorer;
use crate::files::core_access::CoreAccess;
use crate::files::{self, Access};
use crate::ui;
use crate::ui::theme;

/// The largest payload the view reads. A larger entry keeps the binary
/// inspector path and the view says so.
const MAX_MEDIA_BYTES: u64 = 1024 * 1024 * 1024;

enum State {
    Loading,
    Ready {
        report: Box<Report>,
        audio: Option<Entity<AudioPlayer>>,
        note: Option<String>,
    },
    Failed(String),
}

pub struct MediaViewer {
    title: String,
    root_file: PathBuf,
    resource: Arc<ResourcePath>,
    label: String,
    total: Option<u64>,
    access: Access,
    explorer: Entity<Explorer>,
    path: PathBuf,
    state: State,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl MediaViewer {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        root_file: PathBuf,
        resource: Arc<ResourcePath>,
        label: String,
        total: Option<u64>,
        core: Arc<CoreAccess>,
        access: Access,
        explorer: Entity<Explorer>,
        cx: &mut Context<Self>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let path = files::core_access::browse_path(&root_file, &resource);
        let title = label.clone();
        let task = cx.spawn({
            let cancel = cancel.clone();
            let (root_file, resource) = (root_file.clone(), resource.clone());
            let label = label.clone();
            let explorer = explorer.clone();
            async move |this, cx| {
                let result = cx
                    .background_spawn({
                        let cancel = cancel.clone();
                        let (root_file, resource) = (root_file.clone(), resource.clone());
                        async move {
                            let bytes = core
                                .read(&root_file, &resource, MAX_MEDIA_BYTES, &cancel)
                                .map_err(|err| err.to_string())?;
                            let len = bytes.len() as u64;
                            let report = inspect::inspect(
                                &mut Cursor::new(bytes.as_slice()),
                                len,
                                &Options::default(),
                                &cancel,
                            )
                            .map_err(|err| err.to_string())?;
                            let bank = if report.format.map(|format| format.id) == Some("adat") {
                                Some(Bank::open(&bytes).map_err(|err| err.to_string()))
                            } else {
                                None
                            };
                            Ok::<_, String>((Arc::new(bytes), report, bank))
                        }
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.state = match result {
                        Ok((bytes, report, bank)) => {
                            let (audio, note) = match bank {
                                None => (None, None),
                                Some(Ok(bank)) => {
                                    match bank
                                        .streams()
                                        .iter()
                                        .position(|stream| stream.playable())
                                    {
                                        Some(first) => {
                                            let player = cx.new(|cx| {
                                                AudioPlayer::new(
                                                    bytes,
                                                    bank,
                                                    first,
                                                    explorer.clone(),
                                                    root_file.clone(),
                                                    label.clone(),
                                                    cx,
                                                )
                                            });
                                            (Some(player), None)
                                        }
                                        None => (
                                            None,
                                            Some(
                                                "No stream in this container uses a codec this build decodes."
                                                    .to_string(),
                                            ),
                                        ),
                                    }
                                }
                                Some(Err(reason)) => (None, Some(reason)),
                            };
                            State::Ready {
                                report: Box::new(report),
                                audio,
                                note,
                            }
                        }
                        Err(err) => {
                            if cancel.load(Ordering::Relaxed) {
                                State::Failed("Reading the entry was cancelled.".to_string())
                            } else {
                                State::Failed(err)
                            }
                        }
                    };
                    cx.notify();
                })
                .ok();
            }
        });
        Self {
            title,
            root_file,
            resource,
            label,
            total,
            access,
            explorer,
            path,
            state: State::Loading,
            cancel,
            _task: task,
        }
    }

    fn property(&self, label: &'static str, value: impl Into<String>) -> impl IntoElement {
        div()
            .flex()
            .items_start()
            .gap_3()
            .py_1()
            .child(
                div()
                    .w(px(220.))
                    .flex_none()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(label),
            )
            .child(div().flex_1().child(value.into()))
    }

    fn actions(&self, cx: &Context<Self>) -> impl IntoElement {
        let path = self.path.clone();
        let access = self.access.clone();
        let root_file = self.root_file.clone();
        let resource = self.resource.clone();
        let label = self.label.clone();
        let total = self.total;
        let explorer = self.explorer.clone();
        div()
            .flex()
            .gap_2()
            .pt_4()
            .child(
                ui::button("media-inspector", "Open in Binary Inspector").on_click(cx.listener(
                    move |_, _, _, cx| {
                        crate::explorer::open_binary_inspector(path.clone(), access.clone(), cx)
                    },
                )),
            )
            .child(
                ui::button("media-save-as", "Save As…").on_click(cx.listener(
                    move |_, _, _, cx| {
                        let root = root_file.clone();
                        let resource = resource.clone();
                        let label = label.clone();
                        explorer.update(cx, |explorer, cx| {
                            explorer.start_export_resource(root, resource, label, total, cx);
                        });
                    },
                )),
            )
    }
}

/// The fields the KB2 parser establishes. Everything outside this list stays
/// out of the view.
fn kb2_rows(report: &Report) -> Vec<(&'static str, String)> {
    let structure = &report.structure;
    let header = &structure["header"];
    let frames = header["frame_count"].as_u64().unwrap_or_default();
    let numerator = header["rate_numerator"].as_u64().unwrap_or_default();
    let denominator = header["rate_denominator"].as_u64().unwrap_or(1);
    let fps = if denominator > 0 {
        numerator as f64 / denominator as f64
    } else {
        0.
    };
    let duration = if fps > 0. { frames as f64 / fps } else { 0. };
    let mut rows = vec![
        (
            "Variant",
            structure["variant"].as_str().unwrap_or("-").to_string(),
        ),
        ("Frames", frames.to_string()),
        (
            "Size",
            format!(
                "{} × {}",
                header["width"].as_u64().unwrap_or_default(),
                header["height"].as_u64().unwrap_or_default()
            ),
        ),
        (
            "Frame rate",
            format!("{numerator}/{denominator} ({fps:.3} fps)"),
        ),
        ("Duration", format!("{duration:.2} s")),
        (
            "Audio tracks",
            header["tracks"].as_u64().unwrap_or_default().to_string(),
        ),
    ];
    let rates: Vec<String> = structure["audio"]["tracks"]
        .as_array()
        .map(|tracks| {
            tracks
                .iter()
                .map(|track| {
                    format!(
                        "track {}: {} Hz",
                        track["id"].as_u64().unwrap_or_default(),
                        track["rate"].as_u64().unwrap_or_default()
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if !rates.is_empty() {
        rows.push(("Track sample rates", rates.join(", ")));
    }
    rows.push((
        "Flags word",
        format!(
            "{} (meaning unknown)",
            header["flags"].as_u64().unwrap_or_default()
        ),
    ));
    rows.push((
        "Variant word at +0x2C",
        format!(
            "{} (meaning unknown)",
            header["variant_word"].as_u64().unwrap_or_default()
        ),
    ));
    rows
}

fn adat_rows(report: &Report) -> Vec<(&'static str, String)> {
    let structure = &report.structure;
    let mut rows = vec![
        (
            "Variant",
            structure["variant"].as_str().unwrap_or("-").to_string(),
        ),
        (
            "Streams",
            structure["streams"]
                .as_u64()
                .unwrap_or_default()
                .to_string(),
        ),
        (
            "Packets",
            structure["packets"]
                .as_u64()
                .unwrap_or_default()
                .to_string(),
        ),
        (
            "Data blocks",
            structure["blocks"]["data"]
                .as_u64()
                .unwrap_or_default()
                .to_string(),
        ),
    ];
    let rates: Vec<String> = structure["rates"]
        .as_array()
        .map(|rates| {
            rates
                .iter()
                .map(|rate| {
                    format!(
                        "{} Hz: {} records",
                        rate["rate"].as_u64().unwrap_or_default(),
                        rate["records"].as_u64().unwrap_or_default()
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if !rates.is_empty() {
        rows.push(("Sample rates", rates.join(", ")));
    }
    let codecs: Vec<String> = structure["codecs"]
        .as_array()
        .map(|codecs| {
            codecs
                .iter()
                .map(|codec| {
                    format!(
                        "0x{:02X}: {} streams ({})",
                        codec["codec"].as_u64().unwrap_or_default(),
                        codec["streams"].as_u64().unwrap_or_default(),
                        codec["support"].as_str().unwrap_or("unnamed")
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if !codecs.is_empty() {
        rows.push(("Codec byte", codecs.join(", ")));
    }
    let framing = if structure["framing_violations"].as_u64().unwrap_or_default() == 0 {
        "checked, no violation".to_string()
    } else {
        format!(
            "{} violations",
            structure["framing_violations"].as_u64().unwrap_or_default()
        )
    };
    rows.push(("Packet framing", framing));
    rows
}

impl Drop for MediaViewer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Render for MediaViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.state {
            State::Loading => div().child("Reading the entry…").into_any_element(),
            State::Failed(message) => div()
                .text_color(rgb(theme::ERROR))
                .child(message.clone())
                .into_any_element(),
            State::Ready {
                report,
                audio,
                note,
            } => {
                let (rows, playback) = match &report.summary {
                    Some(Summary::Kb2 {
                        variant,
                        frames,
                        width,
                        height,
                        tracks,
                        issues,
                    }) => {
                        let _ = (variant, frames, width, height, tracks, issues);
                        (
                            kb2_rows(report),
                            "Video playback is not supported for this file. The Bink 2 video \
                             decoder is not available in this build."
                                .to_string(),
                        )
                    }
                    Some(Summary::Adat {
                        variant,
                        streams,
                        records,
                        packets,
                        blocks,
                        violations,
                        framing_checked,
                    }) => {
                        let _ = (
                            variant,
                            streams,
                            records,
                            packets,
                            blocks,
                            violations,
                            framing_checked,
                        );
                        let playback = match (audio.is_some(), note) {
                            (true, _) => "Audio plays through the default output device. Opaque \
                                           descriptor values are reported, not interpreted."
                                .to_string(),
                            (false, Some(note)) => note.clone(),
                            (false, None) => "No stream in this container is playable.".to_string(),
                        };
                        (adat_rows(report), playback)
                    }
                    _ => (
                        vec![(
                            "Format",
                            report
                                .format
                                .map(|format| format.name.to_string())
                                .unwrap_or_else(|| "unrecognised".to_string()),
                        )],
                        "Playback is not supported for this file.".to_string(),
                    ),
                };
                match audio {
                    Some(player) => {
                        // The player already names the stream's codec, rate,
                        // channel count and packet count, so only the container
                        // facts the player does not show stay visible.
                        let compact = ["Variant", "Data blocks", "Packet framing"]
                            .iter()
                            .filter_map(|label| {
                                rows.iter()
                                    .find(|(key, _)| key == label)
                                    .map(|(key, value)| format!("{key} {value}"))
                            })
                            .collect::<Vec<_>>()
                            .join(" · ");
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h(px(0.))
                            .gap_2()
                            .child(div().flex().flex_1().min_h(px(0.)).child(player.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(compact),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_DISABLED))
                                    .child(playback),
                            )
                            .into_any_element()
                    }
                    None => div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(
                            rows.into_iter()
                                .map(|(label, value)| self.property(label, value)),
                        )
                        .child(
                            div()
                                .mt_2()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(theme::SURFACE))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(playback),
                        )
                        .into_any_element(),
                }
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .font_family(theme::UI_FONT)
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(theme::BORDER))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(self.path.display().to_string()),
                    ),
            )
            .child(div().flex_1().overflow_hidden().p_3().child(body))
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(theme::BORDER))
                    .child(self.actions(cx)),
            )
    }
}

/// Opens the media view for one archive entry.
#[allow(clippy::too_many_arguments)]
pub fn open(
    root_file: PathBuf,
    resource: Arc<ResourcePath>,
    label: String,
    total: Option<u64>,
    core: Arc<CoreAccess>,
    access: Access,
    explorer: Entity<Explorer>,
    cx: &mut gpui::App,
) {
    let title = label.clone();
    let options = crate::explorer::window_options(&title, gpui::size(px(900.), px(620.)), cx);
    if let Err(err) = cx.open_window(options, |window, cx| {
        ui::close_through_gpui(window, cx);
        cx.new(|cx| {
            MediaViewer::new(
                root_file, resource, label, total, core, access, explorer, cx,
            )
        })
    }) {
        log::error!("failed to open the media view: {err:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(bytes: Vec<u8>) -> Report {
        let len = bytes.len() as u64;
        inspect::inspect(
            &mut Cursor::new(bytes),
            len,
            &Options::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    fn value(rows: &[(&'static str, String)], label: &str) -> String {
        rows.iter()
            .find(|(name, _)| *name == label)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    }

    fn kb2_bytes() -> Vec<u8> {
        // Two frames of 4 bytes with no audio track.
        let entries = 3usize;
        let table = 0x30 + 4 * entries;
        let size = table + 8;
        let mut bytes = vec![0u8; size];
        bytes[..4].copy_from_slice(b"KB2n");
        bytes[4..8].copy_from_slice(&((size - 8) as u32).to_le_bytes());
        bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
        bytes[0x0C..0x10].copy_from_slice(&4u32.to_le_bytes());
        bytes[0x10..0x14].copy_from_slice(&2u32.to_le_bytes());
        bytes[0x14..0x18].copy_from_slice(&320u32.to_le_bytes());
        bytes[0x18..0x1C].copy_from_slice(&240u32.to_le_bytes());
        bytes[0x1C..0x20].copy_from_slice(&30u32.to_le_bytes());
        bytes[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x24..0x28].copy_from_slice(&0x0004_0013u32.to_le_bytes());
        for (index, value) in [table as u32 | 1, table as u32 + 4, size as u32]
            .into_iter()
            .enumerate()
        {
            let at = 0x30 + 4 * index;
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    fn adat_bytes() -> Vec<u8> {
        // Version 1, variant 0xFF21, one stream, no records.
        let mut bytes = vec![0u8; 0x1E];
        bytes[..4].copy_from_slice(b"ADAT");
        bytes[4..8].copy_from_slice(&0xFF21_0001u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x0C..0x10].copy_from_slice(&0x1Eu32.to_le_bytes());
        bytes
    }

    #[test]
    fn kb2_fields_come_from_the_parser() {
        let report = parse(kb2_bytes());
        let rows = kb2_rows(&report);
        assert_eq!(value(&rows, "Variant"), "KB2n");
        assert_eq!(value(&rows, "Frames"), "2");
        assert_eq!(value(&rows, "Size"), "320 × 240");
        assert!(value(&rows, "Frame rate").starts_with("30/1"), "{rows:?}");
        assert_eq!(value(&rows, "Duration"), "0.07 s");
        assert!(value(&rows, "Flags word").contains("meaning unknown"));
    }

    #[test]
    fn adat_fields_come_from_the_parser() {
        let report = parse(adat_bytes());
        let rows = adat_rows(&report);
        assert_eq!(value(&rows, "Variant"), "0x0000FF21");
        assert_eq!(value(&rows, "Streams"), "1");
        assert_eq!(value(&rows, "Packet framing"), "checked, no violation");
        let text = format!("{rows:?}").to_lowercase();
        assert!(!text.contains("opus"), "{rows:?}");
    }
}
