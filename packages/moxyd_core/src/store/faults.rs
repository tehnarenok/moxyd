//! Lets tests watch, slow down and break the storage.

use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use moxyd_storage::Part;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Read,
    Write,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Pass,
    Fail,
    /// Then passes.
    Wait(Duration),
}

type Rule = Arc<dyn Fn(Op, Option<&Part>) -> Action + Send + Sync>;

#[derive(Default)]
pub struct Faults(Mutex<State>);

#[derive(Default)]
struct State {
    rule: Option<Rule>,
    calls: Vec<(Op, Option<Part>)>,
    late: Option<Duration>,
}

impl Faults {
    /// Decides about every call from now on. The part is `None` for a deletion.
    pub fn set(&self, rule: impl Fn(Op, Option<&Part>) -> Action + Send + Sync + 'static) {
        self.lock().rule = Some(Arc::new(rule));
    }

    pub fn clear(&self) {
        self.lock().rule = None;
    }

    /// Calls since the last time.
    pub fn take_calls(&self) -> Vec<(Op, Option<Part>)> {
        std::mem::take(&mut self.lock().calls)
    }

    /// The next answer to a read is already decided, but comes this much later.
    pub fn delay_next_answer(&self, time: Duration) {
        self.lock().late = Some(time);
    }

    pub(super) async fn answer(&self) {
        let late = self.lock().late.take();
        if let Some(time) = late {
            tokio::time::sleep(time).await;
        }
    }

    pub(super) async fn call(&self, op: Op, part: Option<&Part>) -> io::Result<()> {
        let rule = {
            let mut state = self.lock();
            state.calls.push((op, part.cloned()));
            state.rule.clone()
        };
        match rule.map_or(Action::Pass, |rule| rule(op, part)) {
            Action::Pass => Ok(()),
            Action::Fail => Err(io::Error::other("broken by a test")),
            Action::Wait(time) => {
                tokio::time::sleep(time).await;
                Ok(())
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
