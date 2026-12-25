use super::scan::tests::noise;
use super::*;

/// The most work of a block, and what the cuts cost, if no block is too
/// long.
fn judge(plan: &Plan, cuts: &[usize]) -> Option<(u64, u64)> {
    let ends = cuts.iter().copied().chain([plan.costs.len()]);
    let (mut start, mut most) = (0, 0);
    for end in ends {
        assert!(end > start);
        if end - start > plan.longest {
            return None;
        }
        most = most.max(plan.work[end] - plan.work[start]);
        start = end;
    }
    Some((most, cuts.iter().map(|&cut| plan.costs[cut]).sum()))
}

/// Compares the cuts with all others.
#[test]
fn no_cuts_are_better_for_the_budget() {
    let mut state = 1_u64;
    let mut below = |end: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) % end
    };
    let mut needed = 0;
    for _ in 0..500 {
        let count = 1 + below(9) as usize;
        let mut work = vec![0];
        for unit in 0..count {
            work.push(work[unit] + 1 + below(100));
        }
        let plan = Plan {
            work,
            costs: (0..count).map(|_| below(40)).collect(),
            longest: 1 + below(12) as usize,
        };
        let budget = below(120);
        let sets = (0..1_u32 << (count - 1)).filter_map(|set| {
            let cuts = (1..count).filter(|at| set >> (at - 1) & 1 == 1);
            judge(&plan, &cuts.collect::<Vec<_>>())
        });
        let sets: Vec<_> = sets.collect();
        let best = sets.iter().filter(|&&(_, cost)| cost <= budget).min();
        // If a decoder gains little, only blocks that are too long are cut.
        let gains = |most| most <= plan.work[count] / 4 * 3;
        let expected = match best {
            Some(&best) if gains(best.0) => best,
            _ => {
                needed += 1;
                let least = sets.iter().map(|&(_, cost)| cost).min();
                (0, least.unwrap())
            }
        };
        let (most, cost) = judge(&plan, &plan.cuts(budget)).unwrap();
        let found = (if expected.0 == 0 { 0 } else { most }, cost);
        assert_eq!(found, expected, "{:?} {:?} {budget}", plan.work, plan.costs);
    }
    assert!((100..400).contains(&needed), "{needed}");
}

#[test]
fn cuts_go_where_they_cost_little() {
    // Each part has nothing of the others.
    let part = |seed, units: usize| noise(UNIT / 2, seed).repeat(2 * units);
    let mut data = [part(1, 3), part(2, 2), part(3, 3)].concat();
    data.extend_from_within(5 * UNIT..5 * UNIT + 1000);
    let lens = |budget, longest| {
        let blocks = choose(&data, 8 << 20, budget, longest, 2);
        assert!(blocks.concat() == data);
        let lens = blocks.iter().map(|block| block.len());
        lens.collect::<Vec<_>>()
    };
    let last = 3 * UNIT + 1000;
    assert_eq!(lens(9, 100 * UNIT), [3 * UNIT, 2 * UNIT, last]);
    // One of the cuts for less, and none for less than half of that.
    for budget in [8, 5] {
        assert_eq!(lens(budget, 100 * UNIT), [5 * UNIT, last]);
    }
    assert_eq!(lens(4, 100 * UNIT), [data.len()]);
    // No block may be longer than this, whatever that costs.
    assert_eq!(lens(1, 5 * UNIT), [5 * UNIT, last]);
    assert_eq!(lens(1, 3 * UNIT)[..2], [3 * UNIT, 2 * UNIT]);
    assert!(lens(1, UNIT).iter().rev().skip(1).all(|&len| len == UNIT));
}

/// The first output behind a cut can come some units later.
#[test]
fn a_cut_pays_for_what_is_learned_again() {
    let estimate = Estimate {
        sizes: vec![1_000_000; 7],
        coded: vec![0, 640_000, 0, 0, 400, 64_000, 0],
        losses: vec![0, 1, 20, 300, 4000, 50_000, 600_000],
    };
    let plan = Plan::new(&estimate, 6 * UNIT + 1, 7);
    let learned = plan.costs.iter().zip(&estimate.losses);
    let learned = learned.map(|(cost, loss)| cost - loss - 66);
    assert_eq!(
        learned.collect::<Vec<_>>(),
        [512, 2500, 512, 512, 512, 512, 0]
    );
    let work = [
        0, 32_768, 705_536, 738_304, 771_072, 804_240, 901_008, 901_008,
    ];
    assert_eq!(plan.work, work);
}
