use crate::storage::{Error, Result};
use std::time::Duration;
use tokio::sync::watch;

struct Waiter {
    ticket: u64,
    role: (String, String),
    refused_at: Option<u64>,
}

#[derive(Default)]
struct Line {
    completions: u64,
    tickets: u64,
    waiting: Vec<Waiter>,
}

impl Line {
    fn next(&self) -> Option<u64> {
        self.waiting
            .iter()
            .enumerate()
            .find(|(index, waiter)| {
                waiter.refused_at != Some(self.completions)
                    && !self.waiting[..*index]
                        .iter()
                        .any(|earlier| earlier.role == waiter.role)
            })
            .map(|(_, waiter)| waiter.ticket)
    }
}

pub struct Queue(watch::Sender<Line>);

impl Default for Queue {
    fn default() -> Self {
        Self(watch::Sender::new(Line::default()))
    }
}

impl Queue {
    pub fn join(&self, framework: &str, role: &str) -> Place<'_> {
        let mut ticket = 0;
        self.0.send_modify(|line| {
            ticket = line.tickets;
            line.tickets += 1;
            line.waiting.push(Waiter {
                ticket,
                role: (framework.into(), role.into()),
                refused_at: None,
            });
        });
        Place {
            line: &self.0,
            ticket,
        }
    }

    pub fn completed(&self) {
        self.0.send_modify(|line| line.completions += 1);
    }
}

pub struct Place<'a> {
    line: &'a watch::Sender<Line>,
    ticket: u64,
}

impl Place<'_> {
    pub fn is_next(&self) -> bool {
        self.line.borrow().next() == Some(self.ticket)
    }

    pub async fn turn(&self, retry_after: Option<Duration>) -> Result<u64> {
        let mut line = self.line.subscribe();
        let ready = |line: &Line| line.next() == Some(self.ticket);
        if let Some(wait) = retry_after {
            match tokio::time::timeout(wait, line.wait_for(ready)).await {
                Ok(next) => return next.map(|line| line.completions).map_err(|_| Error::Closed),
                Err(_) => self.mark(None),
            }
        }
        line.wait_for(ready)
            .await
            .map(|line| line.completions)
            .map_err(|_| Error::Closed)
    }

    pub fn refused(&self, turn: u64) {
        self.mark(Some(turn));
    }

    fn mark(&self, refused_at: Option<u64>) {
        self.line.send_modify(|line| {
            for waiter in &mut line.waiting {
                if waiter.ticket == self.ticket {
                    waiter.refused_at = refused_at;
                }
            }
        });
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.line
            .send_modify(|line| line.waiting.retain(|waiter| waiter.ticket != self.ticket));
    }
}
