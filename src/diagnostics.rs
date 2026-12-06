//! Read-only measurements of this monitor, sampled by the collector.
use std::mem::zeroed;
use std::time::Instant;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::*;

#[derive(Clone, Debug, Default)]
pub struct Diagnostics {
    pub PrivateCommitPeak: u64,
    pub PrivateResidentPeak: u64,
    /// Percent of one logical CPU; not divided by the machine's CPU count.
    pub CpuAverage: f64,
    pub CpuIntervalPeak: f64,
    pub GdiObjects: u32,
    pub UserObjects: u32,
    pub WriteBytes: u64,
    pub SchedulingDelayPeakMs: u64,
    pub DroppedPoints: u64,
}
pub struct Meter {
    Started: Instant,
    Last: Instant,
    InitialCpu: Option<u64>,
    LastCpu: Option<u64>,
    InitialWrites: Option<u64>,
    pub Values: Diagnostics,
}
impl Default for Meter {
    fn default() -> Self {
        Self {
            Started: Instant::now(),
            Last: Instant::now(),
            InitialCpu: None,
            LastCpu: None,
            InitialWrites: None,
            Values: Diagnostics::default(),
        }
    }
}
fn T(F: FILETIME) -> u64 {
    (F.dwHighDateTime as u64) << 32 | F.dwLowDateTime as u64
}
impl Meter {
    pub fn Sample(
        &mut self,
        Commit: Option<u64>,
        Resident: Option<u64>,
        DelayMs: u64,
        Dropped: u64,
    ) {
        unsafe {
            self.Values.PrivateCommitPeak = self.Values.PrivateCommitPeak.max(Commit.unwrap_or(0));
            self.Values.PrivateResidentPeak =
                self.Values.PrivateResidentPeak.max(Resident.unwrap_or(0));
            self.Values.SchedulingDelayPeakMs = self.Values.SchedulingDelayPeakMs.max(DelayMs);
            self.Values.DroppedPoints = Dropped;
            let H = GetCurrentProcess();
            let (mut A, mut B, mut K, mut U) = (zeroed(), zeroed(), zeroed(), zeroed());
            if GetProcessTimes(H, &mut A, &mut B, &mut K, &mut U) != 0 {
                let Cpu = T(K) + T(U);
                let Initial = *self.InitialCpu.get_or_insert(Cpu);
                if let Some(Previous) = self.LastCpu {
                    let Seconds = self.Last.elapsed().as_secs_f64();
                    if Seconds > 0.0 {
                        self.Values.CpuIntervalPeak = self
                            .Values
                            .CpuIntervalPeak
                            .max(Cpu.saturating_sub(Previous) as f64 / 100_000.0 / Seconds);
                    }
                }
                self.Values.CpuAverage = Cpu.saturating_sub(Initial) as f64
                    / 100_000.0
                    / self.Started.elapsed().as_secs_f64().max(0.001);
                self.LastCpu = Some(Cpu);
                self.Last = Instant::now();
            }
            let mut Io: IO_COUNTERS = zeroed();
            if GetProcessIoCounters(H, &mut Io) != 0 {
                let Initial = *self.InitialWrites.get_or_insert(Io.WriteTransferCount);
                self.Values.WriteBytes = Io.WriteTransferCount.saturating_sub(Initial);
            }
            self.Values.GdiObjects = GetGuiResources(H, GR_GDIOBJECTS);
            self.Values.UserObjects = GetGuiResources(H, GR_USEROBJECTS);
        }
    }
}
