//! The audio player of one ADAT bank: stream list, transport and timeline.
//!
//! Decoding and the output device live on one worker thread that owns the
//! payload, the decoder and the device stream. The UI thread never touches the
//! device: it reads the device's frame counter through a shared handle, so a
//! stalled or closed window cannot leave the timeline running.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::Duration;

use gpui::{
    Bounds, Context, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Render, Task,
    UniformListScrollHandle, Window, canvas, div, fill, prelude::*, px, rgb, size, uniform_list,
};
use lforge_media::{Bank, Decoder, Stream};

use crate::audio::{Output, QUEUE_FRAMES, Shared};
use crate::ui;
use crate::ui::theme;

/// What the transport is doing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Connecting,
    Stopped,
    Playing,
    Paused,
    Ended,
}

impl Transport {
    fn label(&self) -> &'static str {
        match self {
            Transport::Connecting => "Opening the output device",
            Transport::Stopped => "Stopped",
            Transport::Playing => "Playing",
            Transport::Paused => "Paused",
            Transport::Ended => "Ended",
        }
    }
}

enum Command {
    Play,
    Pause,
    Stop,
    Seek(u64),
    Select(usize),
}

enum Event {
    Opened {
        shared: Arc<Shared>,
        device: String,
        channels: u16,
    },
    Ended,
    Failed(String),
}

struct Worker {
    commands: Sender<Command>,
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    fn spawn(bytes: Arc<Vec<u8>>, streams: Vec<Stream>, selected: usize) -> Option<Self> {
        let (commands, incoming) = std::sync::mpsc::channel();
        let (outgoing, events) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("media-audio".into())
            .spawn(move || {
                run(
                    &bytes,
                    &streams,
                    selected,
                    &incoming,
                    &outgoing,
                    &thread_cancel,
                )
            })
            .ok()?;
        Some(Self {
            commands,
            events,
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
    bytes: &Arc<Vec<u8>>,
    streams: &[Stream],
    selected: usize,
    commands: &Receiver<Command>,
    events: &Sender<Event>,
    cancel: &AtomicBool,
) {
    let output = match Output::open() {
        Ok(output) => output,
        Err(reason) => {
            let _ = events.send(Event::Failed(reason));
            return;
        }
    };
    let shared = output.shared();
    let device_channels = output.channels();
    let _ = events.send(Event::Opened {
        shared: Arc::clone(&shared),
        device: output.device().to_string(),
        channels: device_channels,
    });
    let mut decoder = match Decoder::new(bytes, &streams[selected]) {
        Ok(decoder) => decoder,
        Err(err) => {
            let _ = events.send(Event::Failed(err.to_string()));
            return;
        }
    };
    let mut buffer = Vec::new();
    let mut playing = false;
    loop {
        match commands.try_recv() {
            Ok(command) => match command {
                Command::Play => {
                    shared.playing.store(true, Ordering::Relaxed);
                    playing = true;
                }
                Command::Pause => {
                    shared.playing.store(false, Ordering::Relaxed);
                    playing = false;
                }
                Command::Stop => {
                    shared.playing.store(false, Ordering::Relaxed);
                    playing = false;
                    shared.clear();
                    shared.reset_played();
                    decoder.seek(0);
                }
                Command::Seek(frame) => {
                    decoder.seek(frame);
                    shared.clear();
                    shared.reset_played();
                }
                Command::Select(index) => {
                    shared.playing.store(false, Ordering::Relaxed);
                    playing = false;
                    shared.clear();
                    shared.reset_played();
                    match Decoder::new(bytes, &streams[index]) {
                        Ok(fresh) => decoder = fresh,
                        Err(err) => {
                            let _ = events.send(Event::Failed(err.to_string()));
                            return;
                        }
                    }
                }
            },
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return,
        }
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if !playing {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if shared.queued(device_channels) >= QUEUE_FRAMES / 2 {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        match decoder.decode_next(&mut buffer) {
            Ok(0) => {
                shared.playing.store(false, Ordering::Relaxed);
                playing = false;
                let _ = events.send(Event::Ended);
            }
            Ok(_) => {
                let stream = &streams[selected];
                shared.push(&buffer, stream.channels.max(1), device_channels);
            }
            Err(err) => {
                shared.playing.store(false, Ordering::Relaxed);
                playing = false;
                let _ = events.send(Event::Failed(err.to_string()));
            }
        }
    }
}

/// The audio part of the media window for an ADAT bank.
pub struct AudioPlayer {
    bank: Bank,
    shared: Option<Arc<Shared>>,
    device: String,
    device_channels: u16,
    failure: Option<String>,
    worker: Option<Worker>,
    selected: usize,
    transport: Transport,
    base: u64,
    position: u64,
    volume: f32,
    muted: bool,
    message: Option<String>,
    timeline: Option<Bounds<Pixels>>,
    scrubbing: bool,
    scroll: UniformListScrollHandle,
    _ticker: Task<()>,
}

impl AudioPlayer {
    pub fn new(bytes: Arc<Vec<u8>>, bank: Bank, selected: usize, cx: &mut Context<Self>) -> Self {
        let worker = Worker::spawn(Arc::clone(&bytes), bank.streams().to_vec(), selected);
        let mut player = Self {
            bank,
            shared: None,
            device: String::new(),
            device_channels: 2,
            failure: None,
            worker,
            selected,
            transport: Transport::Connecting,
            base: 0,
            position: 0,
            volume: 1.0,
            muted: false,
            message: None,
            timeline: None,
            scrubbing: false,
            scroll: UniformListScrollHandle::new(),
            _ticker: Task::ready(()),
        };
        player._ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let keep = this.update(cx, |this, cx| this.poll(cx)).unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });
        player
    }

    /// Reads the worker's events and the device's frame counter.
    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let mut events = Vec::new();
        if let Some(worker) = &self.worker {
            loop {
                match worker.events.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
        }
        for event in events {
            match event {
                Event::Opened {
                    shared,
                    device,
                    channels,
                } => {
                    self.device = device;
                    self.device_channels = channels;
                    self.shared = Some(shared);
                    if self.transport == Transport::Connecting {
                        self.transport = Transport::Stopped;
                    }
                    self.apply_volume();
                    cx.notify();
                }
                Event::Ended => {
                    self.transport = Transport::Ended;
                    self.position = self.total_frames();
                    cx.notify();
                }
                Event::Failed(reason) => {
                    self.failure = Some(reason);
                    self.transport = Transport::Stopped;
                    cx.notify();
                }
            }
        }
        if let Some(shared) = &self.shared {
            let position = self.base + shared.played();
            let total = self.total_frames();
            if self.transport == Transport::Ended {
                // The decoder reached the last packet; the remaining device
                // frames drain on their own and the timeline reads the end.
                self.position = total;
            } else if position != self.position {
                self.position = position.min(total.max(position));
            }
            if self.transport == Transport::Playing && position >= total && total > 0 {
                self.transport = Transport::Ended;
                self.position = total;
                cx.notify();
            }
            if self.transport == Transport::Playing {
                cx.notify();
            }
        }
        true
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

    fn playable(&self) -> bool {
        self.shared.is_some() && self.worker.is_some() && self.stream().playable()
    }

    fn apply_volume(&self) {
        if let Some(shared) = &self.shared {
            shared
                .volume
                .store(self.volume.to_bits(), Ordering::Relaxed);
            shared.muted.store(self.muted, Ordering::Relaxed);
        }
    }

    fn send(&self, command: Command) {
        if let Some(worker) = &self.worker {
            worker.send(command);
        }
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        if !self.playable() || self.transport == Transport::Playing {
            return;
        }
        if self.position >= self.total_frames() && self.total_frames() > 0 {
            self.seek_to(0, cx);
        }
        self.send(Command::Play);
        self.transport = Transport::Playing;
        self.message = None;
        cx.notify();
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        if self.transport != Transport::Playing {
            return;
        }
        self.send(Command::Pause);
        self.transport = Transport::Paused;
        self.position = self.base + self.shared.as_ref().map_or(0, |shared| shared.played());
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.send(Command::Stop);
        if let Some(shared) = &self.shared {
            shared.playing.store(false, Ordering::Relaxed);
        }
        self.transport = Transport::Stopped;
        self.base = 0;
        self.position = 0;
        cx.notify();
    }

    fn seek_to(&mut self, frame: u64, cx: &mut Context<Self>) {
        let frame = frame.min(self.total_frames());
        self.send(Command::Seek(frame));
        if let Some(shared) = &self.shared {
            shared.clear();
            shared.reset_played();
        }
        self.base = frame;
        self.position = frame;
        if self.transport == Transport::Ended {
            self.transport = Transport::Paused;
        }
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.bank.streams().len() || index == self.selected {
            return;
        }
        let resume = self.transport == Transport::Playing;
        self.send(Command::Select(index));
        self.selected = index;
        self.base = 0;
        self.position = 0;
        self.message = None;
        if resume {
            self.send(Command::Play);
            self.transport = Transport::Playing;
        } else if self.shared.is_some() {
            self.transport = Transport::Stopped;
        }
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
        let playable = self.playable();
        let playing = self.transport == Transport::Playing;
        let total = self.total_frames();
        let fraction = if total == 0 {
            0.0
        } else {
            (self.position as f32 / total as f32).clamp(0.0, 1.0)
        };
        let rate = self.sample_rate();
        let elapsed = Self::clock(self.position, rate);
        let duration = Self::clock(total, rate);
        let volume = (self.volume * 100.0).round() as i32;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(!playable, |el| el.opacity(0.6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        ui::small_button("media-previous", "Previous")
                            .when(!playable, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| this.step_stream(false, cx))),
                    )
                    .child(
                        ui::small_button("media-play", if playing { "Pause" } else { "Play" })
                            .when(!playable, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.transport == Transport::Playing {
                                    this.pause(cx);
                                } else {
                                    this.play(cx);
                                }
                            })),
                    )
                    .child(
                        ui::small_button("media-stop", "Stop")
                            .when(!playable, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    )
                    .child(
                        ui::small_button("media-next", "Next")
                            .when(!playable, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| this.step_stream(true, cx))),
                    )
                    .child(
                        ui::small_button("media-back", "-10 s")
                            .when(!playable, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let step = u64::from(this.sample_rate()) * 10;
                                this.seek_to(this.position.saturating_sub(step), cx);
                            })),
                    )
                    .child(
                        ui::small_button("media-forward", "+10 s")
                            .when(!playable, |el| el.text_color(rgb(theme::TEXT_DISABLED)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let step = u64::from(this.sample_rate()) * 10;
                                this.seek_to(this.position.saturating_add(step), cx);
                            })),
                    )
                    .child(
                        ui::small_button("media-mute", if self.muted { "Unmute" } else { "Mute" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.muted = !this.muted;
                                this.apply_volume();
                                cx.notify();
                            })),
                    )
                    .child(
                        ui::small_button("media-volume-down", "Volume -").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.volume = (this.volume - 0.1).clamp(0.0, 1.0);
                                this.apply_volume();
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        ui::small_button("media-volume-up", "Volume +").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.volume = (this.volume + 0.1).clamp(0.0, 1.0);
                                this.apply_volume();
                                cx.notify();
                            },
                        )),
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
                        self.transport.label(),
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
        let rate = stream.sample_rate;
        let detail = format!(
            "#{selected} · {} · {} Hz · {} channel{} · {} packets · declared {} (unit not established)",
            stream.codec.name(),
            rate,
            stream.channels,
            if stream.channels == 1 { "" } else { "s" },
            stream.packets,
            stream.declared
        );
        let failure = self.failure.clone();
        let playable = self.playable();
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
                    .child(if self.device.is_empty() {
                        String::new()
                    } else {
                        format!("· output {}", self.device)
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
            .child(match failure {
                Some(reason) => div()
                    .text_color(rgb(theme::ERROR))
                    .child(reason)
                    .into_any_element(),
                None => div()
                    .text_color(rgb(theme::TEXT_DISABLED))
                    .child(if playable {
                        "No stream starts on its own; choose Play. Video playback is not supported by this build."
                    } else if self.shared.is_none() && self.worker.is_some() {
                        "Opening the output device…"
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
}
