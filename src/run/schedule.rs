//! The alternating schedule a paired comparison follows.
//!
//! Keeping the schedule as a pure function lets the ordering be tested and
//! printed without provisioning anything.

/// One scheduled invocation: which round and position an arm runs in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScheduledInvocation {
    /// Round number, counting from one.
    pub round: u32,
    /// Position within the round, counting from one.
    pub position: u32,
    /// Index into the arm slice.
    pub arm_index: usize,
}

/// Builds the alternating order two comparison arms follow.
///
/// Odd rounds run A then B; even rounds run B then A. For example, three pairs
/// schedule A,B / B,A / A,B, so both arms see the same position counts as far
/// as an odd number of rounds allows.
///
/// # Examples
///
/// ```
/// use mriya::run::PairedArmSchedule;
///
/// let order = PairedArmSchedule::order(2);
/// assert_eq!(order, vec![0, 1, 1, 0]);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PairedArmSchedule;

impl PairedArmSchedule {
    /// Returns the arm index of every invocation, round by round.
    #[must_use]
    pub fn order(pairs: u32) -> Vec<usize> {
        Self::schedule(pairs)
            .map(|invocation| invocation.arm_index)
            .collect()
    }

    /// Yields the full schedule with round and position labels.
    ///
    /// Invocations are generated one at a time, so the memory a comparison
    /// uses depends on the work it has performed rather than on the requested
    /// pair count. A request for an enormous number of pairs therefore cannot
    /// exhaust memory before the first invocation starts.
    pub fn schedule(pairs: u32) -> impl Iterator<Item = ScheduledInvocation> {
        (0..pairs).flat_map(|round| {
            let arms = if round.is_multiple_of(2) {
                [0_usize, 1]
            } else {
                [1, 0]
            };
            arms.into_iter()
                .enumerate()
                .map(move |(offset, arm_index)| ScheduledInvocation {
                    round: round.saturating_add(1),
                    position: u32::try_from(offset).unwrap_or(0).saturating_add(1),
                    arm_index,
                })
        })
    }
}

#[cfg(test)]
mod tests {
    //! Schedule ordering and labelling.

    use super::PairedArmSchedule;

    #[test]
    fn five_pairs_alternate_the_arm_order() {
        assert_eq!(
            PairedArmSchedule::order(5),
            vec![0, 1, 1, 0, 0, 1, 1, 0, 0, 1]
        );
    }

    #[test]
    fn schedule_labels_each_round_and_position() {
        let schedule = PairedArmSchedule::schedule(5).collect::<Vec<_>>();
        assert_eq!(schedule.len(), 10);

        let first = schedule.first().expect("the first invocation");
        assert_eq!(first.round, 1);
        assert_eq!(first.position, 1);
        assert_eq!(first.arm_index, 0);

        let second = schedule.get(1).expect("the second invocation");
        assert_eq!(second.round, 1);
        assert_eq!(second.position, 2);
        assert_eq!(second.arm_index, 1);

        let third = schedule.get(2).expect("the third invocation");
        assert_eq!(third.round, 2);
        assert_eq!(third.position, 1);
        assert_eq!(third.arm_index, 1);
    }

    #[test]
    fn an_odd_number_of_pairs_gives_the_first_arm_more_first_positions() {
        let schedule = PairedArmSchedule::schedule(5).collect::<Vec<_>>();
        let first_positions = schedule
            .iter()
            .filter(|invocation| invocation.position == 1)
            .filter(|invocation| invocation.arm_index == 0)
            .count();

        assert_eq!(first_positions, 3);
    }

    use proptest::prelude::*;

    proptest! {
        /// Every pair count keeps the alternation, labels and balance.
        #[test]
        fn every_pair_count_alternates_and_balances(pairs in 0_u32..64) {
            let schedule = PairedArmSchedule::schedule(pairs).collect::<Vec<_>>();
            prop_assert_eq!(
                schedule.len(),
                usize::try_from(pairs).unwrap_or(usize::MAX).saturating_mul(2)
            );

            let mut baseline_firsts = 0_usize;
            let mut candidate_firsts = 0_usize;
            for (index, round) in schedule.chunks(2).enumerate() {
                let round_label = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
                let (Some(first), Some(second)) = (round.first(), round.get(1)) else {
                    prop_assert!(false, "every round holds two invocations: {round:?}");
                    return Ok(());
                };
                let expected = if index.is_multiple_of(2) { (0, 1) } else { (1, 0) };
                prop_assert_eq!(first.round, round_label);
                prop_assert_eq!(second.round, round_label);
                prop_assert_eq!(first.position, 1);
                prop_assert_eq!(second.position, 2);
                prop_assert_eq!((first.arm_index, second.arm_index), expected);
                if expected.0 == 0 {
                    baseline_firsts += 1;
                } else {
                    candidate_firsts += 1;
                }
            }
            prop_assert!(baseline_firsts.abs_diff(candidate_firsts) <= 1);
        }
    }
}
