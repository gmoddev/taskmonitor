use crate::model::ProcessIdentity;
use std::collections::{HashMap, VecDeque};

pub const MAX_POINTS: usize = 120_000;
pub const MAX_SERIES: usize = 4096;
pub const NORMAL_POINTS: usize = 120;
pub const WATCH_POINTS: usize = 3600;
pub const GAP_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SeriesKey {
    pub Identity: ProcessIdentity,
    pub IsApplication: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub AtMs: u64,
    pub UnixMs: u64,
    pub PrivateBytes: u64,
    pub ResidentBytes: Option<u64>,
    pub ProcessCount: u32,
    /// Changes whenever group members change, even if their count stays equal.
    pub Composition: u64,
    pub Complete: bool,
}

#[derive(Default)]
pub struct HistoryStore {
    pub Series: HashMap<SeriesKey, VecDeque<Sample>>,
    pub PointCount: usize,
    pub DroppedPoints: u64,
    pub Trends: HashMap<SeriesKey, Trend>,
    Analysis: HashMap<SeriesKey, VecDeque<Sample>>,
    Watched: std::collections::HashSet<SeriesKey>,
    UpdatedAt: HashMap<SeriesKey, u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Trend {
    pub BytesPerMinute: Option<f64>,
    pub DeltaBytes: i128,
    pub DurationMs: u64,
    pub CompositionChanged: bool,
    pub HasGap: bool,
    pub Sustained: bool,
}

impl HistoryStore {
    pub fn Push(&mut self, Key: SeriesKey, Point: Sample, Watched: bool) {
        if !Key.Identity.IsStable() {
            return;
        }
        if !self.Series.contains_key(&Key) && self.Series.len() >= MAX_SERIES {
            if let Some(Oldest) = self
                .Series
                .iter()
                .filter(|(Key, Points)| {
                    !self.Watched.contains(Key)
                        && Points
                            .back()
                            .is_none_or(|Last| Point.AtMs.saturating_sub(Last.AtMs) > 60_000)
                })
                .min_by_key(|(_, Points)| Points.back().map_or(0, |P| P.AtMs))
                .map(|(Key, _)| *Key)
            {
                if let Some(Points) = self.Series.remove(&Oldest) {
                    self.PointCount -= Points.len();
                    self.DroppedPoints += Points.len() as u64;
                }
                self.Analysis.remove(&Oldest);
                self.Trends.remove(&Oldest);
                self.UpdatedAt.remove(&Oldest);
            } else {
                self.DroppedPoints += 1;
                return;
            }
        }
        let WasWatched = self.Watched.contains(&Key);
        if Watched {
            self.Watched.insert(Key);
        } else {
            self.Watched.remove(&Key);
        }
        let Limit = if Watched { WATCH_POINTS } else { NORMAL_POINTS };
        let Points = self.Series.entry(Key).or_default();
        if Points.back().is_some_and(|Last| Last.AtMs >= Point.AtMs) {
            return;
        }
        let OldCapacity = Points.capacity();
        Points.push_back(Point);
        self.PointCount += 1;
        while Points.len() > Limit {
            Points.pop_front();
            self.PointCount -= 1;
        }
        if WasWatched && !Watched {
            Points.shrink_to_fit();
        }
        let Grew = Points.capacity() != OldCapacity;
        let Summaries = self.Analysis.entry(Key).or_default();
        let OldAnalysisCapacity = Summaries.capacity();
        if let Some(Last) = Summaries
            .back_mut()
            .filter(|Last| Last.AtMs / 60_000 == Point.AtMs / 60_000)
        {
            Last.PrivateBytes = Last.PrivateBytes.min(Point.PrivateBytes);
            Last.Complete &= Point.Complete && Last.Composition == Point.Composition;
        } else {
            Summaries.push_back(Point);
            while Summaries.len() > 60 {
                Summaries.pop_front();
            }
        }
        let AnalysisGrew = Summaries.capacity() != OldAnalysisCapacity;
        // Analysis belongs to the collector; the UI reads cached results only.
        if !Point.Complete
            || self
                .UpdatedAt
                .get(&Key)
                .is_none_or(|At| Point.AtMs.saturating_sub(*At) >= 5000)
        {
            let Cached = AnalyzeTrendWithCadence(Summaries, 90_000);
            let Raw = AnalyzeTrend(self.Series.get(&Key).unwrap());
            self.Trends.insert(
                Key,
                Trend {
                    Sustained: Cached.Sustained,
                    ..Raw
                },
            );
            self.UpdatedAt.insert(Key, Point.AtMs);
        }
        if Grew || AnalysisGrew || self.PointCount > MAX_POINTS {
            self.EnforceBudget();
        }
    }

    pub fn AllocatedBytes(&self) -> usize {
        self.Series
            .values()
            .map(|Points| Points.capacity() * std::mem::size_of::<Sample>())
            .sum::<usize>()
            + self
                .Analysis
                .values()
                .map(|Points| Points.capacity() * std::mem::size_of::<Sample>())
                .sum::<usize>()
            + (self.Series.capacity() + self.Analysis.capacity())
                * (std::mem::size_of::<SeriesKey>() + std::mem::size_of::<VecDeque<Sample>>() + 16)
            + self.Trends.capacity()
                * (std::mem::size_of::<SeriesKey>() + std::mem::size_of::<Trend>() + 16)
            + self.UpdatedAt.capacity() * (std::mem::size_of::<SeriesKey>() + 24)
            + self.Watched.capacity() * (std::mem::size_of::<SeriesKey>() + 16)
    }

    fn EnforceBudget(&mut self) {
        while self.PointCount > MAX_POINTS || self.AllocatedBytes() > 10 * 1024 * 1024 {
            let Candidate = self
                .Series
                .iter()
                .filter(|(Key, Points)| {
                    Points.len() > if self.Watched.contains(Key) { 32 } else { 2 }
                })
                .min_by_key(|(Key, Points)| {
                    (
                        self.Watched.contains(Key),
                        Points.front().map_or(0, |P| P.AtMs),
                    )
                })
                .map(|(Key, _)| *Key);
            if let Some(Key) = Candidate {
                let Points = self.Series.get_mut(&Key).unwrap();
                let Count =
                    (Points.len() - if self.Watched.contains(&Key) { 32 } else { 2 }).min(32);
                for _ in 0..Count {
                    Points.pop_front();
                }
                self.PointCount -= Count;
                self.DroppedPoints += Count as u64;
                Points.shrink_to_fit();
            } else {
                // Raw minima are protected. Reduce old analysis summaries next,
                // retaining at least three windows rather than deleting a trace.
                let Key = self
                    .Analysis
                    .iter()
                    .filter(|(_, Points)| Points.len() > 16)
                    .min_by_key(|(_, Points)| Points.front().map_or(0, |P| P.AtMs))
                    .map(|(Key, _)| *Key);
                let Some(Key) = Key else { break };
                let Points = self.Analysis.get_mut(&Key).unwrap();
                Points.pop_front();
                Points.shrink_to_fit();
                self.DroppedPoints += 1;
            }
        }
    }

    pub fn Prune(&mut self, NowMs: u64) {
        self.Series.retain(|_, Points| {
            let Retain = Points
                .back()
                .is_some_and(|Point| NowMs.saturating_sub(Point.AtMs) < 3_600_000);
            if !Retain {
                self.PointCount -= Points.len();
            }
            Retain
        });
        self.Analysis.retain(|Key, _| self.Series.contains_key(Key));
        self.Trends.retain(|Key, _| self.Series.contains_key(Key));
        self.Watched.retain(|Key| self.Series.contains_key(Key));
        self.UpdatedAt
            .retain(|Key, _| self.Series.contains_key(Key));
    }

    pub fn Points(&self, Key: SeriesKey) -> Vec<Sample> {
        self.Series
            .get(&Key)
            .map(|Points| Points.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Disk history owns departed series after a successful flush. Keep live
    /// series and any observations newer than the durable watermark in memory.
    pub fn RetirePersisted(
        &mut self,
        Live: &std::collections::HashSet<SeriesKey>,
        SavedUntil: u64,
    ) {
        self.Series.retain(|Key, Points| {
            let Retain = Live.contains(Key) || Points.iter().any(|P| P.UnixMs > SavedUntil);
            if !Retain {
                self.PointCount -= Points.len();
            }
            Retain
        });
        self.Analysis.retain(|K, _| self.Series.contains_key(K));
        self.Trends.retain(|K, _| self.Series.contains_key(K));
        self.UpdatedAt.retain(|K, _| self.Series.contains_key(K));
        self.Watched.retain(|K| self.Series.contains_key(K));
    }

    pub fn Trend(&self, Key: SeriesKey) -> Trend {
        self.Trends.get(&Key).cloned().unwrap_or_default()
    }

    pub fn Missing(&mut self, Key: SeriesKey, AtMs: u64, UnixMs: u64, Watched: bool) {
        if let Some(Last) = self
            .Series
            .get(&Key)
            .and_then(|Points| Points.back())
            .copied()
        {
            self.Push(
                Key,
                Sample {
                    AtMs,
                    UnixMs,
                    ResidentBytes: None,
                    Complete: false,
                    ..Last
                },
                Watched,
            );
        }
    }
}

pub fn AnalyzeTrend(Points: &VecDeque<Sample>) -> Trend {
    AnalyzeTrendWithCadence(Points, GAP_MS)
}

pub fn AnalyzeTrendWithCadence(Points: &VecDeque<Sample>, AllowedGapMs: u64) -> Trend {
    let (Some(First), Some(Last)) = (Points.front(), Points.back()) else {
        return Trend::default();
    };
    let DurationMs = Last.AtMs.saturating_sub(First.AtMs);
    let DeltaBytes = Last.PrivateBytes as i128 - First.PrivateBytes as i128;
    let CompositionChanged = Points
        .iter()
        .any(|Point| Point.Composition != First.Composition);
    let HasGap = Points.iter().any(|P| !P.Complete)
        || Points
            .iter()
            .zip(Points.iter().skip(1))
            .any(|(A, B)| B.AtMs.saturating_sub(A.AtMs) > AllowedGapMs);
    let Complete = Points.iter().all(|Point| Point.Complete);
    if !Complete || HasGap {
        let Start = Points
            .iter()
            .enumerate()
            .filter(|(Index, Point)| {
                !Point.Complete
                    || Points
                        .get(Index + 1)
                        .is_some_and(|Next| Next.AtMs.saturating_sub(Point.AtMs) > AllowedGapMs)
            })
            .map(|(Index, _)| Index + 1)
            .last()
            .unwrap_or(0);
        if Start > 0 && Start < Points.len() {
            let Tail = Points.iter().skip(Start).copied().collect();
            let mut Result = AnalyzeTrendWithCadence(&Tail, AllowedGapMs);
            Result.DeltaBytes = DeltaBytes;
            Result.DurationMs = DurationMs;
            Result.CompositionChanged = CompositionChanged;
            Result.HasGap = true;
            return Result;
        }
    }
    let Valid = DurationMs >= 30_000 && !HasGap && Complete;
    // Least-squares fit uses time relative to the first observation (not epoch
    // values), avoiding catastrophic cancellation for long-running recordings.
    let BytesPerMinute = if Valid {
        let Count = Points.len() as f64;
        let MeanX = Points
            .iter()
            .map(|Point| (Point.AtMs - First.AtMs) as f64 / 60_000.0)
            .sum::<f64>()
            / Count;
        let MeanY = Points
            .iter()
            .map(|Point| Point.PrivateBytes as f64)
            .sum::<f64>()
            / Count;
        let Numerator = Points
            .iter()
            .map(|Point| {
                let X = (Point.AtMs - First.AtMs) as f64 / 60_000.0;
                (X - MeanX) * (Point.PrivateBytes as f64 - MeanY)
            })
            .sum::<f64>();
        let Denominator = Points
            .iter()
            .map(|Point| {
                let X = (Point.AtMs - First.AtMs) as f64 / 60_000.0;
                (X - MeanX).powi(2)
            })
            .sum::<f64>();
        (Denominator > 0.0).then_some(Numerator / Denominator)
    } else {
        None
    };
    // Conservative triage, not proof of a leak: three rising five-minute lower
    // envelopes, material growth, no membership changes, and no sample gaps.
    let mut Floors = [u64::MAX; 3];
    let mut Counts = [0usize; 3];
    for Point in Points {
        let Age = Last.AtMs.saturating_sub(Point.AtMs);
        if Age < 900_000 {
            let Index = 2 - (Age / 300_000) as usize;
            Floors[Index] = Floors[Index].min(Point.PrivateBytes);
            Counts[Index] += 1;
        }
    }
    let Threshold = (First.PrivateBytes / 100).clamp(1024 * 1024, 64 * 1024 * 1024);
    let Cadence = if Points.len() > 1 {
        DurationMs / (Points.len() - 1) as u64
    } else {
        5000
    };
    let RequiredCount = (240_000 / Cadence.max(1)).clamp(3, 20) as usize;
    let Sustained = Valid
        && !CompositionChanged
        && DurationMs >= 900_000
        && Counts.iter().all(|Count| *Count >= RequiredCount)
        && Floors[0] < Floors[1]
        && Floors[1] < Floors[2]
        && DeltaBytes >= Threshold as i128
        && BytesPerMinute.is_some_and(|Rate| Rate > 0.0);
    // A membership change invalidates comparisons across that boundary, not a
    // later, sufficiently long stable segment. Preserve the descriptive full
    // delta/rate while qualifying sustained growth on the latest segment only.
    let Sustained = if CompositionChanged {
        let Start = Points
            .iter()
            .enumerate()
            .filter(|(_, P)| P.Composition != Last.Composition)
            .map(|(I, _)| I + 1)
            .last()
            .unwrap_or(0);
        let Tail = Points.iter().skip(Start).copied().collect();
        AnalyzeTrendWithCadence(&Tail, AllowedGapMs).Sustained
    } else {
        Sustained
    };
    Trend {
        BytesPerMinute,
        DeltaBytes,
        DurationMs,
        CompositionChanged,
        HasGap,
        Sustained,
    }
}

#[cfg(test)]
mod Tests {
    use super::*;
    fn Key(Pid: u32) -> SeriesKey {
        SeriesKey {
            Identity: ProcessIdentity {
                Pid,
                CreationTime: 100,
                Observation: 0,
            },
            IsApplication: false,
        }
    }
    fn Point(AtMs: u64, Bytes: u64, Composition: u64) -> Sample {
        Sample {
            AtMs,
            UnixMs: AtMs,
            PrivateBytes: Bytes,
            ResidentBytes: Some(Bytes / 2),
            ProcessCount: 1,
            Composition,
            Complete: true,
        }
    }
    #[test]
    fn GrowthHasCorrectUnitsAndWarmup() {
        let mut History = HistoryStore::default();
        for Index in 0..=12 {
            History.Push(Key(1), Point(Index * 5000, Index * 1024 * 1024, 1), false);
        }
        let Trend = History.Trend(Key(1));
        assert!((Trend.BytesPerMinute.unwrap() - 12.0 * 1024.0 * 1024.0).abs() < 1.0);
        assert!(!Trend.Sustained);
    }
    #[test]
    fn MembershipChangesAndGapsCannotBecomeLeakFindings() {
        let mut History = HistoryStore::default();
        History.Push(Key(1), Point(0, 1, 1), true);
        History.Push(Key(1), Point(60_000, 100_000_000, 2), true);
        let Trend = History.Trend(Key(1));
        assert!(Trend.CompositionChanged && Trend.HasGap);
        assert!(Trend.BytesPerMinute.is_none());
    }
    #[test]
    fn HistoryIsBoundedAndUnknownIdentitiesAreSkipped() {
        let mut History = HistoryStore::default();
        for Index in 0..1000 {
            History.Push(Key(1), Point(Index, Index, 1), false);
        }
        assert_eq!(History.PointCount, NORMAL_POINTS);
        let Unknown = SeriesKey {
            Identity: ProcessIdentity {
                Pid: 2,
                CreationTime: 0,
                Observation: 2,
            },
            IsApplication: false,
        };
        History.Push(Unknown, Point(0, 0, 0), false);
        assert_eq!(History.Series.len(), 1);
        History.Prune(4_000_000);
        assert_eq!(History.PointCount, 0);
    }
    #[test]
    fn FlatSawtoothDoesNotTriggerButRisingFloorsDo() {
        let mut Flat = HistoryStore::default();
        let mut Rising = HistoryStore::default();
        for Index in 0..=180 {
            let At = Index * 5000;
            let Saw = (Index % 10) * 1024 * 1024;
            Flat.Push(Key(1), Point(At, 100 * 1024 * 1024 + Saw, 1), true);
            Rising.Push(
                Key(1),
                Point(At, 100 * 1024 * 1024 + Saw + Index * 1024 * 1024, 1),
                true,
            );
        }
        assert!(!Flat.Trend(Key(1)).Sustained);
        assert!(Rising.Trend(Key(1)).Sustained);
    }
    #[test]
    fn GlobalLimitsRemainConsistentAcrossEviction() {
        let mut History = HistoryStore::default();
        for Index in 0..(MAX_SERIES + 10) {
            History.Push(Key(Index as u32), Point(Index as u64, 1, 1), false);
        }
        assert_eq!(History.Series.len(), MAX_SERIES);
        assert_eq!(
            History.PointCount,
            History.Series.values().map(VecDeque::len).sum::<usize>()
        );
        let mut History = HistoryStore::default();
        for Tick in 0..=2000 {
            for Pid in 1..=70 {
                History.Push(Key(Pid), Point(Tick, Tick, 1), true);
            }
        }
        assert!(History.PointCount <= MAX_POINTS);
        assert_eq!(
            History.PointCount,
            History.Series.values().map(VecDeque::len).sum::<usize>()
        );
        assert!(History.DroppedPoints > 0);
    }
    #[test]
    fn PartialMemoryCannotProduceGrowthRate() {
        let mut Points = VecDeque::new();
        Points.push_back(Point(0, 1, 1));
        let mut Partial = Point(60_000, 1_000_000, 1);
        Partial.Complete = false;
        Points.push_back(Partial);
        assert!(AnalyzeTrend(&Points).BytesPerMinute.is_none());
    }
    #[test]
    fn OrdinaryMonitoringGetsLongBaselineWithoutMoreRawSamples() {
        let mut Store = HistoryStore::default();
        for Index in 0..=600 {
            Store.Push(
                Key(1),
                Point(Index * 5000, 10 * 1024 * 1024 + Index * 8192, 1),
                false,
            );
        }
        assert_eq!(Store.Series[&Key(1)].len(), NORMAL_POINTS);
        assert!(Store.Trend(Key(1)).Sustained);
    }
    #[test]
    fn MissingObservationImmediatelyWithholdsRateThenRecovers() {
        let mut Store = HistoryStore::default();
        for Index in 0..=10 {
            Store.Push(Key(1), Point(Index * 5000, Index, 1), false);
        }
        Store.Missing(Key(1), 55_000, 55_000, false);
        assert!(Store.Trend(Key(1)).BytesPerMinute.is_none());
        for Index in 12..=20 {
            Store.Push(Key(1), Point(Index * 5000, Index, 1), false);
        }
        assert!(Store.Trend(Key(1)).BytesPerMinute.is_some());
    }
    #[test]
    fn SevenDaysOfSyntheticSamplesStayBoundedAndKeepActiveTraces() {
        let mut Store = HistoryStore::default();
        for Tick in 0..=7 * 24 * 60 {
            for Pid in 1..=8 {
                Store.Push(
                    Key(Pid),
                    Point(Tick * 60_000, 100_000_000 + (Tick % 20) * 100_000, 1),
                    Pid <= 2,
                );
            }
        }
        assert_eq!(Store.Series.len(), 8);
        assert!(Store.AllocatedBytes() <= 10 * 1024 * 1024);
        assert_eq!(Store.Series[&Key(1)].len(), WATCH_POINTS);
        assert_eq!(Store.Series[&Key(3)].len(), NORMAL_POINTS);
        assert!(!Store.Trend(Key(3)).Sustained);
    }
    #[test]
    fn CapacityPressurePreservesActiveSeriesAndWatchPriority() {
        let mut Store = HistoryStore::default();
        for Tick in 0..=300 {
            for Pid in 1..=700 {
                Store.Push(Key(Pid), Point(Tick * 5000, Tick, 1), Pid == 1);
            }
        }
        assert_eq!(Store.Series.len(), 700);
        assert!(Store.Series.values().all(|P| !P.is_empty()));
        assert!(Store.Series[&Key(1)].len() > Store.Series[&Key(2)].len());
        assert!(Store.AllocatedBytes() <= 10 * 1024 * 1024);
    }
    #[test]
    fn AStableSegmentCanQualifyAfterAnEarlierMembershipChange() {
        let mut Points = VecDeque::new();
        Points.push_back(Point(0, 100_000_000, 1));
        for I in 1..=200 {
            Points.push_back(Point(I * 5000, 100_000_000 + I * 1024 * 1024, 2));
        }
        let T = AnalyzeTrend(&Points);
        assert!(T.CompositionChanged);
        assert!(T.BytesPerMinute.is_some());
        assert!(T.Sustained);
    }
    #[test]
    fn OnlyDurableDepartedSeriesAreRetired() {
        let mut H = HistoryStore::default();
        for (Pid, At) in [(1, 100), (2, 100), (3, 200)] {
            H.Push(Key(Pid), Point(At, 100, 1), true);
        }
        let Live = [Key(1)].into_iter().collect();
        H.RetirePersisted(&Live, 150);
        assert!(H.Series.contains_key(&Key(1)));
        assert!(!H.Series.contains_key(&Key(2)));
        assert!(H.Series.contains_key(&Key(3)));
        assert!(!H.Trends.contains_key(&Key(2)));
        assert!(!H.UpdatedAt.contains_key(&Key(2)));
        H.RetirePersisted(&Live, 250);
        assert_eq!(H.Series.len(), 1);
        assert_eq!(H.PointCount, 1);
    }
}
