//! Draws pages on background threads. The window posts what it wants to see each frame,
//! most urgent first; anything it no longer wants is simply never started.
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui;
use pdf_editor::engine::render_page;
use pdf_editor::model::PageState;

/// Marks added to a page's id for its picture in the print window, and for one without color.
pub const PRINT: u64 = 1 << 63;
pub const GRAY: u64 = 1 << 62;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub uid: u64,
    pub rev: u64,
    pub thumb: bool,
    /// Pixels per point × 100.
    pub scale: u32,
}

pub struct Job {
    pub key: Key,
    pub page: PageState,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<Vec<Job>>,
    wake: Condvar,
}

pub struct Renderer {
    queue: Arc<Queue>,
    done: Receiver<(Key, Option<egui::ColorImage>)>,
    busy: Arc<Mutex<HashSet<Key>>>,
}

impl Renderer {
    pub fn new(ctx: egui::Context) -> Self {
        let queue = Arc::new(Queue::default());
        let busy = Arc::new(Mutex::new(HashSet::new()));
        let (tx, done) = channel();
        let n = std::thread::available_parallelism().map_or(2, |n| n.get()).saturating_sub(1).clamp(1, 4);
        for _ in 0..n {
            let (queue, busy, tx, ctx): (_, _, Sender<_>, _) = (queue.clone(), busy.clone(), tx.clone(), ctx.clone());
            background(move || {
                loop {
                    let job = {
                        let mut q = queue.jobs.lock().unwrap();
                        while q.is_empty() {
                            q = queue.wake.wait(q).unwrap();
                        }
                        let j = q.remove(0);
                        busy.lock().unwrap().insert(j.key);
                        j
                    };
                    let img = render_page(&job.page, job.key.scale as f32 / 100.0)
                        .map(|(w, h, mut px)| {
                            if job.key.uid & GRAY != 0 {
                                crate::print::to_gray(&mut px);
                            }
                            (w, h, px)
                        })
                        .map(|(w, h, px)| egui::ColorImage::from_rgba_premultiplied([w, h], &px));
                    if tx.send((job.key, img)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Renderer { queue, done, busy }
    }

    pub fn finished(&self) -> Vec<(Key, Option<egui::ColorImage>)> {
        let v: Vec<_> = self.done.try_iter().collect();
        let mut b = self.busy.lock().unwrap();
        for (k, _) in &v {
            b.remove(k);
        }
        v
    }

    pub fn want(&self, mut jobs: Vec<Job>) {
        let mut q = self.queue.jobs.lock().unwrap();
        let b = self.busy.lock().unwrap();
        jobs.retain(|j| !b.contains(&j.key));
        let any = !jobs.is_empty();
        *q = jobs;
        drop(q);
        if any {
            self.queue.wake.notify_all();
        }
    }
}

/// A thread with room to spare: deeply nested files use a lot of stack, and running out
/// would close the program.
pub fn background(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(64 << 20).spawn(f).expect("Windows can start a thread");
}
