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
        let mut order =
            Vec::with_capacity(usize::try_from(pairs.saturating_mul(2)).unwrap_or(usize::MAX));
        let mut first_arm_is_zero = true;
        for _ in 0..pairs {
            if first_arm_is_zero {
                order.push(0);
                order.push(1);
            } else {
                order.push(1);
                order.push(0);
            }
            first_arm_is_zero = !first_arm_is_zero;
        }
        order
    }

    /// Returns the full schedule with round and position labels.
    #[must_use]
    pub fn schedule(pairs: u32) -> Vec<ScheduledInvocation> {
        let mut schedule =
            Vec::with_capacity(usize::try_from(pairs.saturating_mul(2)).unwrap_or(usize::MAX));
        let mut round = 0_u32;
        for pair in Self::order(pairs).chunks(2) {
            round = round.saturating_add(1);
            for (offset, arm_index) in pair.iter().enumerate() {
                let position = u32::try_from(offset).unwrap_or(0).saturating_add(1);
                schedule.push(ScheduledInvocation {
                    round,
                    position,
                    arm_index: *arm_index,
                });
            }
        }
        schedule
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
        let schedule = PairedArmSchedule::schedule(5);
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
        let schedule = PairedArmSchedule::schedule(5);
        let first_positions = schedule
            .iter()
            .filter(|invocation| invocation.position == 1)
            .filter(|invocation| invocation.arm_index == 0)
            .count();

        assert_eq!(first_positions, 3);
    }
}
