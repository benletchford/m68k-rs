//! Restarting a 68040 instruction after an access error on a write.
//!
//! A 68040 does not run an instruction again after a write fault: the frame
//! carries the pending write and RTE goes on from there (MC68040UM 8.4.6.7).
//! This core rolls the instruction back and restarts it, so the restart must
//! not repeat what the first run did: a read would see memory the handler has
//! since written, and a write would be applied twice.
//!
//! The data accesses an instruction completes are therefore logged in order.
//! A write fault files the log under its stack frame, and the RTE of that
//! frame hands it to the restarted instruction, whose accesses are answered
//! from the log until it runs out. A write the handler absorbed by clearing
//! WB3S.V joins the log as completed. Accesses are matched by position, so
//! two to the same address stay distinct.

/// Accesses logged for one instruction. The longest runs are the register
/// lists of MOVEM and FMOVEM and a busy FSAVE frame; an instruction that
/// exceeds this restarts without a replay.
const MAX_LOG: usize = 128;

/// Frames remembered at once. A handler may switch to a task that faults in
/// turn, and never return to a frame it abandoned.
const MAX_PENDING: usize = 32;

/// One operand access, at the address and size the instruction asked for: an
/// operand split at a page boundary is still one access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct Access040 {
    pub(crate) write: bool,
    pub(crate) size: u8,
    pub(crate) address: u32,
    /// The value read, or the value to write.
    pub(crate) value: u32,
}

impl Access040 {
    #[inline]
    pub(crate) fn read(address: u32, size: u8, value: u32) -> Self {
        Self {
            write: false,
            size,
            address,
            value,
        }
    }

    #[inline]
    pub(crate) fn write(address: u32, size: u8, value: u32) -> Self {
        Self {
            write: true,
            ..Self::read(address, size, value)
        }
    }

    fn is_same_cycle(&self, other: &Self) -> bool {
        (self.write, self.address, self.size) == (other.write, other.address, other.size)
    }
}

/// What the restarted instruction at `pc` has already done.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Restart {
    /// Whole split store and number of bytes already committed to the bus.
    #[cfg_attr(feature = "serde", serde(default))]
    prefix: Option<(Access040, u8)>,
    pc: u32,
    log: Vec<Access040>,
    /// A write absorbed through a frame this core has no log for (software
    /// moved or built it): the first write to this address is discarded.
    absorbed: Option<u32>,
}

/// A restart waiting for the RTE of its stack frame.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Pending {
    frame: u32,
    format: u8,
    fault_address: u32,
    /// The refused write, unless the fault was on another access.
    refused: Option<Access040>,
    restart: Restart,
}

/// The instruction an access error interrupted, held while its frame is built.
pub(crate) struct Interrupted {
    logging: bool,
    replaying: bool,
    /// The operand that was refused, unless an instruction fetch was.
    pub(crate) operand: Option<Access040>,
}

/// Access log of the current instruction and the restarts it feeds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct Replay040 {
    #[cfg_attr(feature = "serde", serde(skip))]
    prefix: Option<(Access040, u8)>,
    /// Accesses of the current instruction, in order. Transient within one
    /// instruction, like the fields up to `armed`.
    #[cfg_attr(feature = "serde", serde(skip))]
    log: Vec<Access040>,
    /// Completed accesses are logged. Never set on another model.
    #[cfg_attr(feature = "serde", serde(skip))]
    logging: bool,
    /// The log came from an earlier run, and `cursor` entries of it have been
    /// repeated.
    #[cfg_attr(feature = "serde", serde(skip))]
    replaying: bool,
    #[cfg_attr(feature = "serde", serde(skip))]
    cursor: usize,
    #[cfg_attr(feature = "serde", serde(skip))]
    absorbed: Option<u32>,
    #[cfg_attr(feature = "serde", serde(skip))]
    overflowed: bool,
    /// The operand being split at a page boundary, or the one just refused.
    #[cfg_attr(feature = "serde", serde(skip))]
    operand: Option<Access040>,
    /// Some field besides `log` and `logging` needs attention when the next
    /// instruction starts. Keeps [`Self::begin`] short.
    unusual: bool,
    /// Set by RTE for the next instruction.
    armed: Option<Restart>,
    pending: Vec<Pending>,
}

impl Replay040 {
    /// Whether the next instruction restarts one that faulted.
    #[inline]
    pub(crate) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// The state that outlives an instruction. The rest differs between
    /// execution paths, as only the interpreter logs.
    #[cfg(all(
        test,
        feature = "jit",
        target_arch = "x86_64",
        not(target_family = "wasm"),
        not(feature = "trace-profile")
    ))]
    pub(crate) fn restarts(&self) -> impl std::fmt::Debug + '_ {
        (&self.armed, &self.pending)
    }

    /// Whether [`Self::replay`] must see the next data access.
    #[inline]
    pub(crate) fn is_replaying(&self) -> bool {
        self.replaying
    }

    /// Start the instruction at `pc`, as a restart if RTE armed one there.
    #[inline]
    pub(crate) fn begin(&mut self, pc: u32) {
        self.log.clear();
        self.logging = true;
        if self.unusual {
            self.begin_unusual(pc);
        }
    }

    #[cold]
    #[inline(never)]
    fn begin_unusual(&mut self, pc: u32) {
        self.unusual = false;
        self.replaying = false;
        self.absorbed = None;
        self.overflowed = false;
        self.prefix = None;
        self.operand = None;
        if let Some(restart) = self.armed.take()
            && restart.pc == pc
        {
            self.prefix = restart.prefix;
            self.log = restart.log;
            self.absorbed = restart.absorbed;
            self.cursor = 0;
            self.unusual = true;
            self.update_replaying();
        }
    }

    fn update_replaying(&mut self) {
        self.replaying = self.cursor < self.log.len() || self.absorbed.is_some();
    }

    /// The instruction at `pc` was fetched but will be started again later.
    #[cold]
    #[inline(never)]
    pub(crate) fn postpone(&mut self, pc: u32) {
        if self.replaying || self.prefix.is_some() {
            self.replaying = false;
            self.unusual = true;
            self.armed = Some(Restart {
                pc,
                prefix: self.prefix.take(),
                log: std::mem::take(&mut self.log),
                absorbed: self.absorbed.take(),
            });
        }
    }

    /// Stop logging: what runs next is not part of the current instruction
    /// and does not announce its own.
    #[inline]
    pub(crate) fn finish(&mut self) {
        self.logging = false;
        self.replaying = false;
    }

    /// Answer an access of a restarted instruction. Returns the value the
    /// earlier run read or wrote, or None when the access has to run.
    #[cold]
    #[inline(never)]
    pub(crate) fn replay(&mut self, access: Access040) -> Option<u32> {
        // Nested word splits can contain a completed byte followed by a
        // live one. Skip only cycles wholly inside the committed prefix.
        if !self.logging {
            let (store, bytes) = self.prefix?;
            let offset = access.address.wrapping_sub(store.address);
            return (access.write
                && offset < u32::from(bytes)
                && offset + u32::from(access.size) <= u32::from(bytes))
            .then_some(access.value);
        }
        if let Some(done) = self.log.get(self.cursor).copied() {
            if done.is_same_cycle(&access) {
                self.cursor += 1;
                self.update_replaying();
                return Some(done.value);
            }
            // The handler changed what the instruction does. The rest of the
            // log describes another run.
            self.log.truncate(self.cursor);
        }
        // What the instruction logs from here on is not for this run.
        self.cursor = usize::MAX;
        let absorbed = access.write && self.absorbed == Some(access.address);
        if absorbed {
            self.absorbed = None;
            self.completed(access);
        }
        self.update_replaying();
        absorbed.then_some(access.value)
    }

    /// Log an access that ran.
    #[inline]
    pub(crate) fn completed(&mut self, access: Access040) {
        if !self.logging {
            if access.write
                && let Some(store) = self.operand
                && store.write
            {
                let end = access.address.wrapping_sub(store.address) as u8 + access.size;
                self.prefix = Some((store, end));
            }
            return;
        }
        if self.log.len() < self.log.capacity() {
            self.log.push(access);
        } else {
            self.push_slow(access);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_slow(&mut self, access: Access040) {
        if self.log.len() < MAX_LOG {
            self.log.reserve_exact(MAX_LOG - self.log.len());
            self.log.push(access);
        } else {
            self.overflowed = true;
            self.unusual = true;
        }
    }

    /// Note the operand an access error is about to be raised for. The parts
    /// of a split operand do not replace it.
    #[cold]
    #[inline(never)]
    pub(crate) fn refuse(&mut self, access: Access040) {
        if self.logging {
            self.operand = Some(access);
            self.unusual = true;
        }
    }

    /// Start an operand that takes several bus cycles. They are not accesses
    /// of their own, so logging pauses until [`Self::end_split`], which gets
    /// the result of this call.
    #[cold]
    #[inline(never)]
    pub(crate) fn begin_split(&mut self, access: Access040) -> bool {
        let logging = std::mem::take(&mut self.logging);
        if logging {
            self.operand = Some(access);
            self.unusual = true;
            self.prefix = self
                .prefix
                .filter(|(store, _)| store.is_same_cycle(&access));
            self.replaying = self.prefix.is_some();
        }
        logging
    }

    /// `value` is None if a cycle of the operand faulted.
    #[cold]
    #[inline(never)]
    pub(crate) fn end_split(&mut self, logging: bool, value: Option<u32>) {
        if logging
            && let Some(value) = value
            && let Some(operand) = self.operand.take()
        {
            self.prefix = None;
            self.logging = true;
            self.completed(Access040 { value, ..operand });
            // The operand ran, so an earlier run's log is used up.
            self.replaying = self.absorbed.is_some();
        }
    }

    /// An access error interrupts the instruction: stop logging, so that the
    /// frame is not taken for a part of it.
    #[cold]
    #[inline(never)]
    pub(crate) fn interrupt(&mut self) -> Interrupted {
        let operand = self.operand.take();
        Interrupted {
            logging: std::mem::take(&mut self.logging) || operand.is_some(),
            replaying: std::mem::take(&mut self.replaying),
            operand,
        }
    }

    /// File the log under the access error frame just stacked at `frame`.
    #[cold]
    #[inline(never)]
    pub(crate) fn fault(
        &mut self,
        interrupted: Interrupted,
        frame: u32,
        pc: u32,
        fault_address: u32,
    ) {
        // An older restart filed here lost its frame to this one.
        self.pending.retain(|p| p.frame != frame);
        let refused = interrupted.operand.filter(|operand| operand.write);
        let replaying = interrupted.replaying;
        // Nothing to preserve before the first write: a read fault restarts
        // the instruction on the 68040 too.
        let replays = refused.is_some() || replaying || self.log.iter().any(|access| access.write);
        if !interrupted.logging || self.overflowed || !replays {
            return;
        }
        let restart = Restart {
            pc,
            prefix: self.prefix.take(),
            log: std::mem::take(&mut self.log),
            absorbed: self.absorbed.take().filter(|_| replaying),
        };
        self.file(Pending {
            frame,
            format: 7,
            fault_address,
            refused,
            restart,
        });
    }

    /// A trace exception came between the RTE and the restart: file the
    /// restart under the trace frame.
    #[cold]
    #[inline(never)]
    pub(crate) fn traced(&mut self, frame: u32) {
        if let Some(restart) = self.armed.take() {
            self.pending.retain(|p| p.frame != frame);
            self.file(Pending {
                frame,
                format: 2,
                fault_address: 0,
                refused: None,
                restart,
            });
        }
    }

    fn file(&mut self, pending: Pending) {
        if self.pending.len() == MAX_PENDING {
            self.pending.remove(0);
        }
        self.pending.push(pending);
    }

    /// RTE of the format $7 frame at `frame`. `absorbed` is the write-back
    /// address if the handler cleared WB3S.V of a refused write, and whether
    /// the SSW reports an ATC fault.
    #[cold]
    #[inline(never)]
    pub(crate) fn return_from_fault(
        &mut self,
        frame: u32,
        pc: u32,
        fault_address: u32,
        absorbed: Option<(u32, bool)>,
    ) {
        let filed = self.take(frame, 7);
        self.unusual = true;
        self.armed = match filed {
            Some(p) if p.fault_address == fault_address => {
                // A changed PC abandons the instruction.
                (p.restart.pc == pc).then(|| {
                    let mut restart = p.restart;
                    if absorbed.is_some() {
                        restart.prefix = None;
                        restart.log.extend(p.refused);
                    }
                    restart
                })
            }
            // Without a log, only an ATC fault is known to be a data write.
            _ => match absorbed {
                Some((address, true)) => Some(Restart {
                    pc,
                    prefix: None,
                    log: Vec::new(),
                    absorbed: Some(address),
                }),
                _ => None,
            },
        };
    }

    /// RTE of the format $2 frame at `frame`.
    #[cold]
    #[inline(never)]
    pub(crate) fn return_from_trace(&mut self, frame: u32, pc: u32) {
        if self.pending.is_empty() {
            return;
        }
        self.unusual = true;
        self.armed = self
            .take(frame, 2)
            .map(|p| p.restart)
            .filter(|restart| restart.pc == pc);
    }

    fn take(&mut self, frame: u32, format: u8) -> Option<Pending> {
        let at = self
            .pending
            .iter()
            .position(|p| (p.frame, p.format) == (frame, format))?;
        Some(self.pending.remove(at))
    }
}
