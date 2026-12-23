// SPDX-License-Identifier: AGPL-3.0-only
//! Finds sensors on the hub and keeps the connection across restarts of the sensor DSP.

use crate::ssc::{self, Event, Message, Suid};
use crate::sys::{Addr, Packet, Qrtr};
use std::io;
use std::time::{Duration, Instant};

/// The hub announces new sensors by itself. Asking again covers an answer lost while the
/// DSP was starting; the pause doubles up to this limit and ends once everything is found.
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_LIMIT: Duration = Duration::from_secs(60);

pub enum News {
    Found(Suid),
    Hall { near: bool, status: u64 },
    /// The sensor DSP stopped or restarted; earlier states are void.
    Lost,
    Deadline,
}

pub struct Hub {
    qrtr: Qrtr,
    server: Option<Addr>,
    wanted: Vec<(String, Option<Suid>)>,
    queue: std::collections::VecDeque<News>,
    txn: u16,
    retry: Duration,
}

impl Hub {
    pub fn new(types: &[&str]) -> io::Result<Hub> {
        Ok(Hub {
            qrtr: Qrtr::watch(ssc::SERVICE)?,
            server: None,
            wanted: types.iter().map(|t| (t.to_string(), None)).collect(),
            queue: Default::default(),
            txn: 0,
            retry: RETRY_FIRST,
        })
    }

    pub fn missing(&self) -> Vec<&str> {
        self.wanted.iter().filter(|w| w.1.is_none()).map(|w| w.0.as_str()).collect()
    }

    pub fn enable(&mut self, id: Suid) -> io::Result<()> {
        self.request(|txn| ssc::enable_on_change(txn, id))
    }

    fn request(&mut self, build: impl FnOnce(u16) -> Vec<u8>) -> io::Result<()> {
        let Some(server) = self.server else { return Ok(()) };
        self.txn = self.txn % u16::MAX + 1;
        self.qrtr.send(server, &build(self.txn))
    }

    fn ask(&mut self) {
        let types: Vec<String> = self.missing().iter().map(|t| t.to_string()).collect();
        for t in types {
            // A DSP that goes away right now is reported as ServerDown.
            if let Err(e) = self.request(|txn| ssc::find(txn, &t)) {
                eprintln!("sensor hub: request failed: {e}");
            }
        }
    }

    fn forget(&mut self) {
        self.retry = RETRY_FIRST;
        self.wanted.iter_mut().for_each(|w| w.1 = None);
    }

    pub fn next(&mut self, deadline: Option<Instant>) -> io::Result<News> {
        loop {
            if let Some(news) = self.queue.pop_front() {
                return Ok(news);
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left == Some(Duration::ZERO) {
                return Ok(News::Deadline);
            }
            let retry = (self.server.is_some() && !self.missing().is_empty()).then_some(self.retry);
            let limit = [left, retry].into_iter().flatten().min();
            match self.qrtr.next(limit)? {
                Packet::Timeout => {
                    if limit == retry {
                        self.retry = (self.retry * 2).min(RETRY_LIMIT);
                        self.ask();
                    }
                }
                Packet::ServerUp(addr) => {
                    self.forget();
                    self.server = Some(addr);
                    self.ask();
                }
                Packet::ServerDown(addr) => {
                    if self.server == Some(addr) {
                        self.server = None;
                        self.forget();
                        return Ok(News::Lost);
                    }
                }
                Packet::Data(from, _) if self.server != Some(from) => {}
                Packet::Data(_, data) => {
                    let message = ssc::parse(data);
                    self.handle(message);
                }
            }
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Result { txn, result, error } if result != 0 => {
                eprintln!("sensor hub: request {txn} refused, error {error}; trying again");
                self.forget();
            }
            Message::Events(events) => {
                for event in events {
                    match event {
                        Event::Sensors { data_type, ids } => {
                            let Some(id) = ids.first().copied() else { continue };
                            for w in self.wanted.iter_mut().filter(|w| w.0 == data_type) {
                                if w.1.replace(id) != Some(id) {
                                    self.queue.push_back(News::Found(id));
                                }
                            }
                        }
                        Event::Hall { id, near, status } => {
                            if self.wanted.iter().any(|w| w.1 == Some(id)) {
                                self.queue.push_back(News::Hall { near, status });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
