use summary_lib::{Measurements, Summary, Weighted};

#[test]
fn weighted_mean() {
    let w = Weighted {
        values: vec![1.0, 2.0, 3.0],
        weights: vec![1.0, 1.0, 2.0],
    };
    // (1*1 + 2*1 + 3*2) / 4 = 9 / 4 = 2.25
    assert_eq!(w.summary(), "n=3 weighted_mean=2.25 min=1.00 max=3.00");
}

#[test]
fn empty_weighted() {
    assert_eq!(Weighted::default().summary(), "n=0");
}

#[test]
fn unequal_lengths_use_shorter() {
    let w = Weighted {
        values: vec![2.0, 4.0, 8.0],
        weights: vec![1.0, 1.0],
    };
    assert_eq!(w.summary(), "n=2 weighted_mean=3.00 min=2.00 max=4.00");

    let w2 = Weighted {
        values: vec![5.0],
        weights: vec![2.0, 2.0],
    };
    assert_eq!(w2.summary(), "n=1 weighted_mean=5.00 min=5.00 max=5.00");
}

#[test]
fn zero_total_weight() {
    let w = Weighted {
        values: vec![1.0, 2.0],
        weights: vec![0.0, 0.0],
    };
    assert_eq!(w.summary(), "n=2 weighted_mean=0.00 min=1.00 max=2.00");
}

#[test]
fn measurements_still_works() {
    let m = Measurements {
        values: vec![1.0, 2.0, 3.0],
    };
    assert_eq!(m.summary(), "n=3 mean=2.00 min=1.00 max=3.00");
}
