//! Single-flight display controller with debounce, anti-starvation max-wait,
//! bit-for-bit diffing, and graceful shutdown clear-and-sleep.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use tracing::{error, warn};

use crate::epd::{Render, Rp1Display};
use crate::error::Result;
use crate::frame::{Frame, Rotation};

pub const RENDER_DEBOUNCE_COOLDOWN: Duration = Duration::from_millis(500);
pub const RENDER_MAX_WAIT_DEADLINE: Duration = Duration::from_secs(2);

pub struct Display<R: Render> {
    renderer: Arc<Mutex<R>>,
    cancel: Arc<AtomicBool>,
    rotation: Rotation,
}

impl<R: Render> Clone for Display<R> {
    fn clone(&self) -> Self {
        Self {
            renderer: Arc::clone(&self.renderer),
            cancel: Arc::clone(&self.cancel),
            rotation: self.rotation,
        }
    }
}

impl Display<Rp1Display> {
    pub fn open(rotation: Rotation) -> Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let renderer = Rp1Display::open(Arc::clone(&cancel))?;
        Ok(Self::new(renderer, cancel, rotation))
    }
}

impl<R: Render> Display<R> {
    pub fn new(renderer: R, cancel: Arc<AtomicBool>, rotation: Rotation) -> Self {
        Self {
            renderer: Arc::new(Mutex::new(renderer)),
            cancel,
            rotation,
        }
    }

    pub async fn handle_display_loop(&self, mut rx: watch::Receiver<Frame>) {
        let init_renderer = Arc::clone(&self.renderer);
        if let Err(error) = tokio::task::spawn_blocking(move || {
            init_renderer
                .lock()
                .expect("display lock must succeed")
                .init()
        })
        .await
        .expect("display init task must not panic")
        {
            error!("Failed to initialize e-paper display due to {error}");
        }

        let mut last_displayed: Option<Frame> = None;
        let mut max_deadline: Option<Instant> = None;
        let mut flush_deadline: Option<Instant> = None;

        loop {
            let sleep_until_flush = async {
                match flush_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            };

            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    if last_displayed.is_none() {
                        // Render the screen's first real frame immediately.
                        flush_deadline = Some(Instant::now());
                    } else {
                        arm_deadlines(&mut max_deadline, &mut flush_deadline);
                    }
                }
                _ = sleep_until_flush => {
                    max_deadline = None;
                    flush_deadline = None;
                    let frame = rx.borrow_and_update().clone();
                    if last_displayed.as_ref() != Some(&frame) {
                        let render_target = Arc::clone(&self.renderer);
                        let to_render = frame.clone();
                        let rotation = self.rotation;
                        match tokio::task::spawn_blocking(move || {
                            render_target
                                .lock()
                                .expect("display lock must succeed")
                                .render(&to_render, rotation)
                        })
                        .await
                        .expect("display render task must not panic")
                        {
                            Ok(()) => last_displayed = Some(frame),
                            Err(error) => {
                                error!("Failed to render frame to e-paper display due to {error}")
                            }
                        }
                    }
                }
            }
        }
    }

    pub async fn clear_and_sleep(&self) {
        self.cancel.store(true, Ordering::Release);
        let renderer = Arc::clone(&self.renderer);
        if let Err(error) = tokio::task::spawn_blocking(move || {
            renderer
                .lock()
                .expect("display lock must succeed")
                .clear_and_sleep()
        })
        .await
        .expect("display shutdown task must not panic")
        {
            warn!("Failed to clear and sleep display on exit due to {error}, ignored");
        }
    }
}

fn arm_deadlines(max_deadline: &mut Option<Instant>, flush_deadline: &mut Option<Instant>) {
    let now = Instant::now();
    let max_at = *max_deadline.get_or_insert(now + RENDER_MAX_WAIT_DEADLINE);
    *flush_deadline = Some((now + RENDER_DEBOUNCE_COOLDOWN).min(max_at));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockState {
        inits: usize,
        renders: Vec<Frame>,
        cleared: bool,
    }

    struct MockRender {
        state: Arc<Mutex<MockState>>,
        rendered: Arc<tokio::sync::Notify>,
    }

    impl Render for MockRender {
        fn init(&mut self) -> Result<()> {
            self.state.lock().expect("lock must succeed").inits += 1;
            Ok(())
        }
        fn render(&mut self, frame: &Frame, _: Rotation) -> Result<()> {
            self.state
                .lock()
                .expect("lock must succeed")
                .renders
                .push(frame.clone());
            self.rendered.notify_one();
            Ok(())
        }
        fn clear_and_sleep(&mut self) -> Result<()> {
            self.state.lock().expect("lock must succeed").cleared = true;
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn display_loop_waits_for_first_frame_debounces_skips_identical_and_clears() {
        let state = Arc::new(Mutex::new(MockState::default()));
        let rendered = Arc::new(tokio::sync::Notify::new());
        let (tx, rx) = watch::channel(Frame::empty());
        let display = Display::new(
            MockRender {
                state: Arc::clone(&state),
                rendered: Arc::clone(&rendered),
            },
            Arc::new(AtomicBool::new(false)),
            Rotation::Deg90,
        );
        let loop_display = display.clone();
        let task = tokio::spawn(async move { loop_display.handle_display_loop(rx).await });

        let mut first = Frame::empty();
        first.set_pixel(0, 0, true);
        tx.send(first.clone()).expect("send must succeed");
        rendered.notified().await;
        assert_eq!(
            state.lock().expect("lock must succeed").renders,
            vec![first]
        );

        let mut f1 = Frame::empty();
        f1.set_pixel(1, 1, true);
        let mut f2 = Frame::empty();
        f2.set_pixel(2, 2, true);
        tx.send(f1).expect("send must succeed");
        tokio::time::advance(Duration::from_millis(200)).await;
        tx.send(f2.clone()).expect("send must succeed");
        tokio::time::advance(Duration::from_millis(550)).await;
        rendered.notified().await;
        assert_eq!(state.lock().expect("lock must succeed").renders.len(), 2);

        tx.send(f2).expect("send must succeed");
        tokio::time::advance(Duration::from_millis(600)).await;
        tokio::task::yield_now().await;
        assert_eq!(state.lock().expect("lock must succeed").renders.len(), 2);

        task.abort();
        let _ = task.await;
        display.clear_and_sleep().await;
        assert!(state.lock().expect("lock must succeed").cleared);
    }
}
