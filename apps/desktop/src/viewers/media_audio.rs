//! The audio player of one ADAT bank: stream list, transport and timeline.
//!
//! The engine owns the decoder, the converter and the device, and runs on one
//! worker thread. The window only sends commands and shows the newest status it
//! was handed, so a stalled or closed device cannot leave the timeline running
//! and the UI thread never touches the audio callback.
//!
//! The status line separates the codec byte, the declared value (whose unit is
//! not established), the device and the conversion, so nothing is presented as
//! a duration that the evidence does not support.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::time::{Duration, Instant};

use gpui::{
    Bounds, Context, Entity, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Render,
    Task, UniformListScrollHandle, Window, canvas, div, fill, prelude::*, px, rgb, size,
    uniform_list,
};
use lforge_media::{Bank, Stream};

use crate::audio::{Command, Engine, HostBackend, Status, Transport};
use crate::explorer::Explorer;
use crate::ui;
use crate::ui::theme;

/// How often the worker publishes a status while nothing changes.
const PUBLISH_INTERVAL: Duration = Duration::from_millis(50);

enum Message {
    Status(Box<Status>),
    Failed(String),
}

struct Worker {
    commands: Sender<Command>,
    statuses: Receiver<Message>,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    fn spawn(bytes: Arc<Vec<u8>>, streams: Vec<Stream>, selected: usize) -> Option<Self> {
        let (commands, incoming) = std::sync::mpsc::channel();
        let (outgoing, statuses) = std::sync::mpsc::sync_channel(4);
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("media-audio".into())
            .spawn(move || {
                run(
                    bytes,
                    streams,
                    selected,
                    &incoming,
                    &outgoing,
                    &thread_cancel,
                )
            })
            .ok()?;
        Some(Self {
            commands,
            statuses,
            cancel,
            thread: Some(thread),
        })
    }

    fn send(&self, command: Command) -> bool {
        self.commands.send(command).is_ok()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    bytes: Arc<Vec<u8>>,
    streams: Vec<Stream>,
    selected: usize,
    commands: &Receiver<Command>,
    statuses: &SyncSender<Message>,
    cancel: &AtomicBool,
) {
    let mut engine = match Engine::new(bytes, streams, selected, Box::new(HostBackend)) {
        Ok(engine) => engine,
        Err(reason) => {
            let _ = statuses.send(Message::Failed(reason));
            return;
        }
    };
    let mut published = Instant::now() - PUBLISH_INTERVAL;
    let mut last: Option<Status> = None;
    loop {
        loop {
            match commands.try_recv() {
                Ok(command) => {
                    engine.apply(command);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let changed = engine.poll();
        let status = engine.status();
        let due =
            changed || last.as_ref() != Some(&status) || published.elapsed() >= PUBLISH_INTERVAL;
        if due {
            // A full channel means the window is behind. The newest status is
            // the one that matters, so a dropped publish is harmless.
            let _ = statuses.try_send(Message::Status(Box::new(status.clone())));
            published = Instant::now();
            last = Some(status);
        }
        let sleep = if engine.is_running() {
            Duration::from_millis(3)
        } else {
            Duration::from_millis(12)
        };
        std::thread::sleep(sleep);
    }
}

/// The audio part of the media window for an ADAT bank.
pub struct AudioPlayer {
    bank: Bank,
    bytes: Arc<Vec<u8>>,
    explorer: Entity<Explorer>,
    root_file: PathBuf,
    label: String,
    shared: Option<Status>,
    worker: Option<Worker>,
    selected: usize,
    volume: f32,
    muted: bool,
    failure: Option<String>,
    timeline: Option<Bounds<Pixels>>,
    scrubbing: bool,
    scroll: UniformListScrollHandle,
    _ticker: Task<()>,
}

impl AudioPlayer {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bytes: Arc<Vec<u8>>,
        bank: Bank,
        selected: usize,
        explorer: Entity<Explorer>,
        root_file: PathBuf,
        label: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let worker = Worker::spawn(Arc::clone(&bytes), bank.streams().to_vec(), selected);
        let mut player = Self {
            bank,
            bytes,
            explorer,
            root_file,
            label,
            shared: None,
            worker,
            selected,
            volume: 1.0,
            muted: false,
            failure: None,
            timeline: None,
            scrubbing: false,
            scroll: UniformListScrollHandle::new(),
            _ticker: Task::ready(()),
        };
        player._ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(60))
                    .await;
                let keep = this.update(cx, |this, cx| this.poll(cx)).unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });
        player
    }

    /// Takes the newest status the worker published.
    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let mut messages = Vec::new();
        if let Some(worker) = &self.worker {
            loop {
                match worker.statuses.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
        }
        let mut changed = false;
        for message in messages {
            match message {
                Message::Status(status) => {
                    if self.shared.as_ref() != Some(status.as_ref()) {
                        self.shared = Some(*status);
                        changed = true;
                    }
                }
                Message::Failed(reason) => {
                    self.failure = Some(reason);
                    changed = true;
                }
            }
        }
        if changed {
            cx.notify();
        }
        true
    }

    fn status(&self) -> Option<&Status> {
        self.shared.as_ref()
    }

    fn transport(&self) -> Transport {
        self.shared
            .as_ref()
            .map_or(Transport::Connecting, |status| status.transport)
    }

    fn stream(&self) -> &Stream {
        &self.bank.streams()[self.selected]
    }

    fn total_frames(&self) -> u64 {
        self.stream().frames
    }

    fn sample_rate(&self) -> u32 {
        self.stream().sample_rate.max(1)
    }

    fn position(&self) -> u64 {
        self.shared.as_ref().map_or(0, |status| status.position)
    }

    /// Whether transport commands can act right now.
    fn ready(&self) -> bool {
        self.stream().playable() && self.failure.is_none()
    }

    fn send(&self, command: Command) {
        if let Some(worker) = &self.worker {
            worker.send(command);
        }
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        if !self.ready() || self.transport() == Transport::Playing {
            return;
        }
        self.send(Command::Play);
        cx.notify();
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        if self.transport() != Transport::Playing {
            return;
        }
        self.send(Command::Pause);
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.send(Command::Stop);
        cx.notify();
    }

    fn seek_to(&mut self, frame: u64, cx: &mut Context<Self>) {
        let frame = frame.min(self.total_frames());
        self.send(Command::Seek(frame));
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.bank.streams().len() || index == self.selected {
            return;
        }
        self.send(Command::Select(index));
        self.selected = index;
        self.failure = None;
        cx.notify();
    }

    fn step_stream(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.bank.streams().len();
        if count < 2 {
            return;
        }
        let index = if forward {
            (self.selected + 1) % count
        } else {
            (self.selected + count - 1) % count
        };
        self.select(index, cx);
        self.scroll
            .scroll_to_item(index, gpui::ScrollStrategy::Center);
    }

    fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        self.volume = volume.clamp(0.0, 1.0);
        self.send(Command::Volume(self.volume));
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        self.send(Command::Mute(self.muted));
        cx.notify();
    }

    fn fraction_at(&self, position: Point<Pixels>) -> Option<f32> {
        let bounds = self.timeline?;
        let width = f32::from(bounds.size.width);
        if width <= 0.0 {
            return None;
        }
        Some(((f32::from(position.x) - f32::from(bounds.left())) / width).clamp(0.0, 1.0))
    }

    fn seek_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let frame = fraction_to_frame(fraction, self.total_frames());
        self.seek_to(frame, cx);
    }

    fn clock(frames: u64, rate: u32) -> String {
        let rate = u64::from(rate.max(1));
        let seconds = frames / rate;
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }

    /// Asks for a destination and writes the selected stream to it as WAV.
    fn export_wav(&mut self, cx: &mut Context<Self>) {
        let stream = self.stream().clone();
        if !stream.playable() {
            return;
        }
        let name = wav_name(&self.label, stream.index);
        let bytes = Arc::clone(&self.bytes);
        self.explorer.update(cx, |explorer, cx| {
            explorer.start_export_wav(self.root_file.clone(), name, bytes, stream, cx);
        });
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(stream) = self.bank.streams().get(index) else {
            return div().into_any_element();
        };
        let selected = index == self.selected;
        let playable = stream.playable();
        let label = if stream.channels == 1 {
            "mono"
        } else {
            "stereo"
        };
        let duration = Self::clock(stream.frames, stream.sample_rate);
        let detail = if playable {
            format!(
                "{} · {} kHz · {} · {}",
                stream.codec.name(),
                stream.sample_rate / 1000,
                label,
                duration
            )
        } else {
            format!("{} · not decodable by this build", stream.codec.name())
        };
        div()
            .id(("media-stream", index))
            .flex()
            .items_center()
            .gap_2()
            .h(px(22.))
            .px_2()
            .rounded_sm()
            .when(selected, |el| el.bg(rgb(theme::SELECTION)))
            .hover(|el| el.bg(rgb(theme::HOVER)))
            .when(!playable, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
            .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)))
            .child(
                div()
                    .w(px(44.))
                    .flex_none()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("#{index}")),
            )
            .child(div().flex_1().truncate().child(detail))
            .into_any_element()
    }

    fn transport_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.ready();
        let playing = self.transport() == Transport::Playing;
        let total = self.total_frames();
        let position = self.position();
        let fraction = if total == 0 {
            0.0
        } else {
            (position as f32 / total as f32).clamp(0.0, 1.0)
        };
        let rate = self.sample_rate();
        let elapsed = Self::clock(position, rate);
        let duration = Self::clock(total, rate);
        let volume = (self.volume * 100.0).round() as i32;
        let can_export = self.stream().playable();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(!ready, |el| el.opacity(0.6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        ui::small_button("media-previous", "Previous")
                            .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| this.step_stream(false, cx))),
                    )
                    .child(
                        ui::small_button("media-play", if playing { "Pause" } else { "Play" })
                            .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.transport() == Transport::Playing {
                                    this.pause(cx);
                                } else {
                                    this.play(cx);
                                }
                            })),
                    )
                    .child(
                        ui::small_button("media-stop", "Stop")
                            .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    )
                    .child(
                        ui::small_button("media-next", "Next")
                            .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| this.step_stream(true, cx))),
                    )
                    .child(
                        ui::small_button("media-back", "-10 s")
                            .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let step = u64::from(this.sample_rate()) * 10;
                                this.seek_to(this.position().saturating_sub(step), cx);
                            })),
                    )
                    .child(
                        ui::small_button("media-forward", "+10 s")
                            .when(!ready, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let step = u64::from(this.sample_rate()) * 10;
                                this.seek_to(this.position().saturating_add(step), cx);
                            })),
                    )
                    .child(
                        ui::small_button("media-mute", if self.muted { "Unmute" } else { "Mute" })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
                    )
                    .child(
                        ui::small_button("media-volume-down", "Volume -").on_click(cx.listener(
                            |this, _, _, cx| {
                                let volume = this.volume - 0.1;
                                this.set_volume(volume, cx);
                            },
                        )),
                    )
                    .child(
                        ui::small_button("media-volume-up", "Volume +").on_click(cx.listener(
                            |this, _, _, cx| {
                                let volume = this.volume + 0.1;
                                this.set_volume(volume, cx);
                            },
                        )),
                    )
                    .child(
                        ui::small_button("media-export-wav", "Export WAV…")
                            .when(!can_export, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| this.export_wav(cx))),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!("{volume}%")),
                    ),
            )
            .child(
                div()
                    .id("media-timeline")
                    .relative()
                    .h(px(22.))
                    .w_full()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            let Some(fraction) = this.fraction_at(event.position) else {
                                return;
                            };
                            this.scrubbing = true;
                            this.seek_fraction(fraction, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if !this.scrubbing {
                            return;
                        }
                        if let Some(fraction) = this.fraction_at(event.position) {
                            this.seek_fraction(fraction, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.scrubbing = false;
                            cx.notify();
                        }),
                    )
                    .child(canvas(
                        {
                            let player = cx.entity();
                            move |bounds, _, cx| {
                                player.update(cx, |player, _| player.timeline = Some(bounds));
                            }
                        },
                        move |bounds, _, window, _| {
                            let track = Bounds::new(
                                Point {
                                    x: bounds.left(),
                                    y: bounds.top() + px(8.),
                                },
                                size(bounds.size.width, px(6.)),
                            );
                            window.paint_quad(fill(track, rgb(theme::SURFACE)));
                            let played = Bounds::new(
                                track.origin,
                                size(track.size.width * fraction, track.size.height),
                            );
                            if fraction > 0.0 {
                                window.paint_quad(fill(played, rgb(theme::ACCENT)));
                            }
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("{elapsed} / {duration}"))
                    .child(format!(
                        "{} · stream {} of {}",
                        self.transport().label(),
                        self.selected + 1,
                        self.bank.streams().len()
                    )),
            )
    }
}

impl Render for AudioPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let streams = self.bank.streams().len();
        let selected = self.selected;
        // The list takes what the transport, the details and the status line
        // leave of the window.
        let list_height = (f32::from(window.bounds().size.height) - 330.0).max(120.0);
        let stream = self.stream().clone();
        let detail = format!(
            "#{selected} · {} · {} Hz · {} channel{} · {} packets · declared {} (unit not established)",
            stream.codec.name(),
            stream.sample_rate,
            stream.channels,
            if stream.channels == 1 { "" } else { "s" },
            stream.packets,
            stream.declared
        );
        let failure = self.failure.clone();
        let status = self.status().cloned();
        let device = status
            .as_ref()
            .map(|status| status.device.clone())
            .unwrap_or_default();
        let message = status.as_ref().and_then(|status| status.message.clone());
        let converted = status.as_ref().is_some_and(|status| status.converted);
        let ready = self.ready();
        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("{streams} streams"))
                    .child(if device.is_empty() {
                        String::new()
                    } else {
                        format!("· output {device}")
                    })
                    .child(if converted {
                        format!("· converted from {} Hz", stream.sample_rate)
                    } else {
                        String::new()
                    }),
            )
            .child(
                div()
                    .flex()
                    .h(px(list_height))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .rounded_md()
                    .child(
                        uniform_list(
                            "media-streams",
                            streams,
                            cx.processor(move |this, range: Range<usize>, _, cx| {
                                range
                                    .map(|index| this.render_row(index, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .flex_1(),
                    ),
            )
            .child(div().flex_none().text_sm().child(detail))
            .child(self.transport_bar(cx))
            .child(match (failure, message) {
                (Some(reason), _) => div()
                    .text_color(rgb(theme::ERROR))
                    .child(reason)
                    .into_any_element(),
                (None, Some(message)) => div()
                    .text_color(rgb(theme::ERROR))
                    .child(message)
                    .into_any_element(),
                (None, None) => div()
                    .text_color(rgb(theme::TEXT_DISABLED))
                    .child(if ready {
                        "No stream starts on its own; choose Play. Video playback is not supported by this build."
                    } else {
                        "This stream is not decodable by this build."
                    })
                    .into_any_element(),
            })
    }
}

/// Maps a 0..=1 position on the timeline to a frame.
pub fn fraction_to_frame(fraction: f32, total: u64) -> u64 {
    (fraction.clamp(0.0, 1.0) as f64 * total as f64).round() as u64
}

/// The suggested file name for a stream export: the bank and the stream index.
fn wav_name(label: &str, stream: usize) -> String {
    let stem = label
        .rsplit(['!', '/', '\\'])
        .next()
        .unwrap_or(label)
        .trim();
    let stem = stem
        .strip_suffix(".awc")
        .or_else(|| stem.strip_suffix(".AWC"))
        .unwrap_or(stem);
    let sanitized: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('_').to_string();
    let sanitized = if sanitized.is_empty() {
        "stream".to_string()
    } else {
        sanitized
    };
    format!("{sanitized}-stream-{stream}.wav")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_formats_minutes_and_seconds() {
        assert_eq!(AudioPlayer::clock(0, 48_000), "0:00");
        assert_eq!(AudioPlayer::clock(48_000, 48_000), "0:01");
        assert_eq!(AudioPlayer::clock(48_000 * 61, 48_000), "1:01");
    }

    #[test]
    fn a_seek_fraction_maps_inside_the_stream() {
        assert_eq!(fraction_to_frame(-0.5, 1_000), 0);
        assert_eq!(fraction_to_frame(0.5, 1_000), 500);
        assert_eq!(fraction_to_frame(2.0, 1_000), 1_000);
    }

    #[test]
    fn the_export_name_identifies_the_bank_and_the_stream() {
        assert_eq!(
            wav_name("D:/GTA VI/audio.rpf!0x0C8D.rpf!rad_ad_chaceys_01.awc", 3),
            "rad_ad_chaceys_01-stream-3.wav"
        );
        assert_eq!(wav_name("0x1D85D5BD", 0), "0x1D85D5BD-stream-0.wav");
        // A label with nothing usable still yields a name.
        assert_eq!(wav_name("!!!", 2), "stream-stream-2.wav");
    }
}
