//! The thread that does everything that could make the window wait.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use crate::memory::ranges::Ranges;
use crate::memory::saved;
use crate::memory::snapshot::{self, Stage, Totals};
use crate::sys::nt::{self, Empty, Status};
use crate::sys::window::{Waker, Window};
use crate::view::Table;
use crate::view::files::Files;
use crate::view::find::{Query, find};

pub enum Job {
    /// Reads memory. `in_stages` hands over each part as soon as it is known.
    Read {
        in_stages: bool,
    },
    /// Runs commands from the Empty menu, in this order, and then reads memory.
    Empty(Vec<Empty>),
    Find {
        table: Arc<dyn Table>,
        columns: usize,
        query: Query,
        from: Option<usize>,
    },
    Save(PathBuf, Files),
    Open(PathBuf),
    /// Frees something large, which takes Windows a few milliseconds.
    Discard(Box<dyn Send>),
}

pub enum News {
    Totals(Totals, Arc<Ranges>),
    /// Every page is counted, but the file names are not in yet.
    Counted(Files),
    /// With the time the whole reading took.
    Complete(Files, Duration),
    ReadFailed(Status),
    /// The commands that were run, and those of them that Windows refused.
    Emptied(Vec<Empty>, Vec<(Empty, Status)>),
    /// The row that was found, in the table that was searched.
    Found(Arc<dyn Table>, Query, Option<usize>),
    Saved(PathBuf, io::Result<()>),
    Opened(PathBuf, io::Result<Files>),
}

pub struct Worker {
    jobs: Sender<Job>,
    news: Receiver<News>,
    waker: Waker,
}

impl Worker {
    pub fn start() -> io::Result<Self> {
        let (jobs, inbox) = channel();
        let (outbox, news) = channel();
        let waker = Waker::default();
        let tell = {
            let waker = waker.clone();
            move |news| {
                // Nobody is listening once the window is closed, and then nobody needs to know.
                let _ = outbox.send(news);
                waker.wake();
            }
        };
        thread::Builder::new().spawn(move || {
            nt::enable_privileges();
            for job in inbox {
                run(job, &tell);
            }
        })?;
        Ok(Self { jobs, news, waker })
    }

    /// Wakes this window whenever there is news, and right away for news that is already there.
    pub fn wake(&self, window: Window) {
        self.waker.attach(window);
    }

    pub fn send(&self, job: Job) {
        // The worker only stops when this sender is gone.
        let _ = self.jobs.send(job);
    }

    pub fn next_news(&self) -> Option<News> {
        self.news.try_recv().ok()
    }
}

fn run(job: Job, tell: &dyn Fn(News)) {
    match job {
        Job::Read { in_stages } => read(in_stages, tell),
        Job::Empty(what) => {
            // One that fails does not keep the others from running.
            let refused = what.iter().filter_map(|&what| Some((what, nt::empty(what).err()?))).collect();
            tell(News::Emptied(what, refused));
            read(false, tell);
        }
        Job::Find { table, columns, query, from } => {
            let row = find(&*table, columns, &query, from);
            tell(News::Found(table, query, row));
        }
        Job::Save(path, files) => {
            let result = saved::save(&path, &files.snapshot, &files.names);
            tell(News::Saved(path, result));
        }
        Job::Open(path) => {
            let result = saved::open(&path);
            let files = result.map(|(snapshot, names)| Files { snapshot: snapshot.into(), names: names.into() });
            tell(News::Opened(path, files));
        }
        Job::Discard(old) => drop(old),
    }
}

fn read(in_stages: bool, tell: &dyn Fn(News)) {
    let mut files = Files::default();
    let result = snapshot::read(|stage| match stage {
        Stage::Totals(totals, ranges) if in_stages => tell(News::Totals(totals, ranges)),
        Stage::Totals(..) => {}
        Stage::Counted(snapshot) => {
            files.snapshot = snapshot;
            if in_stages {
                tell(News::Counted(files.clone()));
            }
        }
        Stage::Named(names, time) => {
            files.names = names;
            tell(News::Complete(files.clone(), time));
        }
    });
    if let Err(status) = result {
        tell(News::ReadFailed(status));
    }
}
