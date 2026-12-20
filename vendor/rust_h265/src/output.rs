//! Picture output in display order: the "output order DPB" operation of
//! spec C.5.2.
//!
//! Used when the decoder is created with `Decoder::with_display_order`.
//! Decoded pictures with PicOutputFlag = 1 wait here ("needed for output")
//! until the bumping process (C.5.2.4) releases them in POC order. Bumping
//! runs before each picture is decoded (C.5.2.2) and after it (C.5.2.3).
//! At an IRAP picture that starts a new coded video sequence the waiting
//! pictures are either all output or, when NoOutputOfPriorPicsFlag is 1,
//! discarded without output.

use std::collections::VecDeque;

use crate::decoder::Frame;
use crate::sps::Sps;

/// DPB limits of the highest temporal sub-layer (HighestTid) of the active
/// SPS, which is what the SPS parser stores.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OutputLimits {
    /// sps_max_num_reorder_pics
    max_num_reorder: usize,
    /// SpsMaxLatencyPictures, when sps_max_latency_increase_plus1 != 0.
    max_latency_pictures: Option<u32>,
    /// sps_max_dec_pic_buffering_minus1 + 1
    max_dec_pic_buffering: usize,
}

impl OutputLimits {
    pub(crate) fn from_sps(sps: &Sps) -> Self {
        let reorder = sps.sps_max_num_reorder_pics;
        let plus1 = sps.sps_max_latency_increase_plus1;
        Self {
            max_num_reorder: reorder as usize,
            // SpsMaxLatencyPictures = sps_max_num_reorder_pics +
            // sps_max_latency_increase_plus1 - 1 (spec 7.4.3.2.1).
            // (plus1 itself is any u32 below 2^32 - 1.)
            max_latency_pictures: (plus1 != 0).then(|| reorder.saturating_add(plus1 - 1)),
            max_dec_pic_buffering: sps.sps_max_dec_pic_buffering_minus1 as usize + 1,
        }
    }
}

/// A picture's frame as the output process holds it. With frame threading
/// a picture enters the output process when its last slice has been
/// handed to its thread, before its samples exist: its frame is `Pending`
/// until the thread finishes (`OutputQueue::resolve`).
enum Slot {
    Ready(Frame),
    Pending(u64),
    /// The picture's thread produced no frame (it failed); output skips it.
    Gone,
}

struct Waiting {
    poc: i32,
    slot: Slot,
    /// PicLatencyCount (spec C.5.2.3).
    latency: u32,
}

/// Pictures waiting for output plus the frames already released.
#[derive(Default)]
pub(crate) struct OutputQueue {
    /// Pictures marked "needed for output".
    waiting: Vec<Waiting>,
    /// Frames released by bumping, in output order, not yet taken.
    ready: VecDeque<Slot>,
}

impl OutputQueue {
    /// The bumping process (C.5.2.4): output the waiting picture with the
    /// smallest POC. Returns false when nothing is waiting.
    fn bump(&mut self) -> bool {
        let Some(i) = (0..self.waiting.len()).min_by_key(|&i| self.waiting[i].poc) else {
            return false;
        };
        let w = self.waiting.remove(i);
        self.ready.push_back(w.slot);
        true
    }

    fn latency_exceeded(&self, limits: &OutputLimits) -> bool {
        limits
            .max_latency_pictures
            .is_some_and(|max| self.waiting.iter().any(|w| w.latency >= max))
    }

    /// Output every waiting picture, in POC order.
    pub(crate) fn output_all(&mut self) {
        while self.bump() {}
    }

    /// C.5.2.2, before decoding an IRAP picture with NoRaslOutputFlag = 1
    /// that is not the first picture: the waiting pictures are discarded
    /// without output when NoOutputOfPriorPicsFlag is 1, and all output
    /// otherwise.
    pub(crate) fn start_new_sequence(&mut self, no_output_of_prior_pics: bool) {
        if no_output_of_prior_pics {
            self.waiting.clear();
        } else {
            self.output_all();
        }
    }

    /// C.5.2.2, before decoding any other picture, after its reference
    /// picture set has been applied. `is_referenced(poc)` says whether the
    /// DPB picture with that POC is still used for reference, and
    /// `referenced` is how many DPB pictures are. A waiting picture that is
    /// also referenced occupies one DPB slot, not two.
    pub(crate) fn before_picture(
        &mut self,
        limits: &OutputLimits,
        referenced: usize,
        is_referenced: impl Fn(i32) -> bool,
    ) {
        loop {
            let waiting_only = self
                .waiting
                .iter()
                .filter(|w| !is_referenced(w.poc))
                .count();
            let fullness = referenced + waiting_only;
            let must_bump = self.waiting.len() > limits.max_num_reorder
                || self.latency_exceeded(limits)
                || fullness >= limits.max_dec_pic_buffering;
            if !must_bump || !self.bump() {
                break;
            }
        }
    }

    /// C.5.2.3, once the current picture is decoded: `frame` is the picture
    /// when PicOutputFlag = 1, `None` otherwise ("not needed for output").
    pub(crate) fn after_picture(&mut self, limits: &OutputLimits, frame: Option<Frame>) {
        let entry = frame.map(|f| (f.pic_order_cnt, Slot::Ready(f)));
        self.add_picture(limits, entry);
    }

    /// As `after_picture`, for a picture still decoding on its thread
    /// (frame threading): its frame is filled in by `resolve(id, ..)`.
    pub(crate) fn after_picture_pending(&mut self, limits: &OutputLimits, id: u64, poc: i32) {
        self.add_picture(limits, Some((poc, Slot::Pending(id))));
    }

    /// The frame of pending picture `id` (`None`: it has none).
    pub(crate) fn resolve(&mut self, id: u64, frame: Option<Frame>) {
        let mut frame = Some(frame);
        let slots = self
            .waiting
            .iter_mut()
            .map(|w| &mut w.slot)
            .chain(self.ready.iter_mut());
        for slot in slots {
            if matches!(slot, Slot::Pending(p) if *p == id) {
                *slot = match frame.take().flatten() {
                    Some(f) => Slot::Ready(f),
                    None => Slot::Gone,
                };
                return;
            }
        }
    }

    fn add_picture(&mut self, limits: &OutputLimits, entry: Option<(i32, Slot)>) {
        if let Some((poc, slot)) = entry {
            for w in &mut self.waiting {
                if w.poc > poc {
                    w.latency += 1;
                }
            }
            self.waiting.push(Waiting {
                poc,
                slot,
                latency: 0,
            });
        }
        while (self.waiting.len() > limits.max_num_reorder || self.latency_exceeded(limits))
            && self.bump()
        {}
    }

    /// Take the next frame released for output. `None` also while the next
    /// one is still decoding on its thread.
    pub(crate) fn pop(&mut self) -> Option<Frame> {
        loop {
            match self.ready.front()? {
                Slot::Pending(_) => return None,
                Slot::Gone => {
                    self.ready.pop_front();
                }
                Slot::Ready(_) => match self.ready.pop_front() {
                    Some(Slot::Ready(f)) => return Some(f),
                    _ => unreachable!(),
                },
            }
        }
    }
}
