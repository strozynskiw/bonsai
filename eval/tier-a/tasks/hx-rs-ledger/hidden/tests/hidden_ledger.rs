use ledger::{
    allocate, Account, AccountKind, AllocError, Balance, Chart, IncomeStatement, Invoice,
    InvoiceLine, Journal, JournalError, Money, Posting, TrialBalance,
};

fn chart() -> Chart {
    let mut chart = Chart::new();
    chart.add(Account::new("1000", "Cash", AccountKind::Asset)).unwrap();
    chart.add(Account::new("2000", "Payable", AccountKind::Liability)).unwrap();
    chart.add(Account::new("4000", "Sales", AccountKind::Income)).unwrap();
    chart.add(Account::new("5000", "Supplies", AccountKind::Expense)).unwrap();
    chart.add(Account::new("5100", "Tax", AccountKind::Expense)).unwrap();
    chart.add(Account::new("5200", "Fees", AccountKind::Expense)).unwrap();
    chart
}

fn money(text: &str) -> Money {
    Money::parse(text).unwrap()
}

fn assert_allocation(total: i64, weights: &[i64]) {
    let shares = allocate(Money::from_minor(total), weights).unwrap();
    assert_eq!(shares.len(), weights.len());
    let sum: i128 = shares.iter().map(|share| share.minor() as i128).sum();
    assert_eq!(sum, total as i128, "shares for {weights:?} must add up to {total}");
    let weight_total: i128 = weights.iter().map(|weight| *weight as i128).sum();
    for (share, weight) in shares.iter().zip(weights) {
        let exact = total as i128 * *weight as i128;
        let delta = share.minor() as i128 * weight_total - exact;
        assert!(
            delta.abs() < weight_total,
            "share {} of weights {weights:?} is more than one minor unit from its exact value",
            share.minor()
        );
    }
}

#[test]
fn allocations_add_up_to_the_total() {
    let totals = [
        1i64, 2, 3, 7, 99, 100, 101, 10_000, 123_457, -1, -2, -3, -7, -99, -100, -101, -10_000,
        -123_457,
    ];
    let weightings: [&[i64]; 9] = [
        &[1],
        &[1, 1],
        &[1, 1, 1],
        &[1, 2],
        &[2, 1],
        &[1000, 2000, 3000],
        &[1, 0, 1],
        &[5, 3, 2, 7],
        &[1, 1, 1, 1, 1, 1],
    ];
    for total in totals {
        for weights in weightings {
            assert_allocation(total, weights);
        }
    }
}

#[test]
fn zero_weight_shares_stay_zero() {
    let shares = allocate(money("1.00"), &[0, 5, 0]).unwrap();
    assert_eq!(shares[0], Money::from_minor(0));
    assert_eq!(shares[1], money("1.00"));
    assert_eq!(shares[2], Money::from_minor(0));

    let shares = allocate(Money::from_minor(1), &[1, 0, 1]).unwrap();
    assert_eq!(shares[1].minor(), 0);
    assert_eq!(shares[0].minor() + shares[2].minor(), 1);
}

#[test]
fn very_large_totals_split_exactly() {
    assert_allocation(i64::MAX, &[1, 1, 1]);
    assert_allocation(i64::MAX, &[3, 5, 7]);
    assert_allocation(i64::MIN, &[1, 2, 3]);
    assert_allocation(i64::MIN, &[1, 1]);
}

#[test]
fn bad_weights_are_rejected() {
    assert_eq!(allocate(money("1.00"), &[]), Err(AllocError::NoWeights));
    assert_eq!(allocate(money("1.00"), &[0, 0]), Err(AllocError::ZeroWeightTotal));
    assert_eq!(allocate(money("1.00"), &[3, -1]), Err(AllocError::NegativeWeight(1)));
}

#[test]
fn uneven_invoice_tax_keeps_the_journal_balanced() {
    let mut journal = Journal::new(chart());
    let invoice = Invoice {
        reference: "INV-7".to_string(),
        lines: vec![
            InvoiceLine { account: "5000".to_string(), amount: money("10.00") },
            InvoiceLine { account: "5000".to_string(), amount: money("20.00") },
            InvoiceLine { account: "5200".to_string(), amount: money("30.00") },
        ],
        tax: money("1.00"),
        tax_account: "5100".to_string(),
        payable_account: "2000".to_string(),
    };
    journal.record_invoice(&invoice).unwrap();
    journal.validate().unwrap();
    assert_eq!(journal.entries()[0].total(), Money::from_minor(0));

    let trial = TrialBalance::from_journal(&journal);
    assert!(trial.is_balanced(), "trial balance is off by {}", trial.imbalance());
    assert_eq!(trial.debit_total, money("61.00"));
    assert_eq!(trial.credit_total, money("61.00"));
    assert_eq!(trial.get("5100").unwrap().debit, money("1.00"));
    assert_eq!(trial.get("2000").unwrap().credit, money("61.00"));

    let statement = IncomeStatement::from_journal(&journal);
    assert_eq!(statement.expenses, money("61.00"));
    assert_eq!(statement.net(), money("-61.00"));
}

#[test]
fn uneven_refund_tax_keeps_the_journal_balanced() {
    let mut journal = Journal::new(chart());
    let invoice = Invoice {
        reference: "INV-8".to_string(),
        lines: vec![
            InvoiceLine { account: "5000".to_string(), amount: money("10.00") },
            InvoiceLine { account: "5000".to_string(), amount: money("20.00") },
            InvoiceLine { account: "5200".to_string(), amount: money("30.00") },
        ],
        tax: money("-1.00"),
        tax_account: "5100".to_string(),
        payable_account: "2000".to_string(),
    };
    journal.record_invoice(&invoice).unwrap();
    journal.validate().unwrap();

    let trial = TrialBalance::from_journal(&journal);
    assert!(trial.is_balanced(), "trial balance is off by {}", trial.imbalance());
    assert_eq!(trial.get("5100").unwrap().credit, money("1.00"));
    assert_eq!(trial.get("2000").unwrap().credit, money("59.00"));
    assert_eq!(IncomeStatement::from_journal(&journal).expenses, money("59.00"));
}

#[test]
fn split_entries_allocate_exactly() {
    let mut journal = Journal::new(chart());
    let accounts = vec!["5000".to_string(), "5200".to_string(), "5000".to_string()];
    journal
        .record_split("SPLIT", money("1.00"), &[1, 1, 1], &accounts, "1000")
        .unwrap();
    journal.validate().unwrap();
    assert_eq!(journal.entries()[0].total(), Money::from_minor(0));

    let trial = TrialBalance::from_journal(&journal);
    assert!(trial.is_balanced(), "trial balance is off by {}", trial.imbalance());

    let balance = Balance::from_journal(&journal);
    let supplies = balance.get("5000").minor();
    let fees = balance.get("5200").minor();
    assert_eq!(supplies + fees, 100);
    assert!(supplies >= 0 && fees >= 0);
    assert!(supplies <= 100 && fees <= 100);
    assert_eq!(balance.get("1000"), money("-1.00"));
    assert_eq!(balance.total(), Money::from_minor(0));
}

#[test]
fn many_uneven_invoices_stay_balanced() {
    let mut journal = Journal::new(chart());
    let nets = ["0.01", "0.07", "1.13", "9.97", "33.33"];
    for (index, net) in nets.iter().enumerate() {
        let invoice = Invoice {
            reference: format!("INV-{index}"),
            lines: vec![
                InvoiceLine { account: "5000".to_string(), amount: money(net) },
                InvoiceLine { account: "5200".to_string(), amount: money("0.02") },
                InvoiceLine { account: "5000".to_string(), amount: money("0.03") },
            ],
            tax: money("0.01"),
            tax_account: "5100".to_string(),
            payable_account: "2000".to_string(),
        };
        journal.record_invoice(&invoice).unwrap();
    }
    journal.validate().unwrap();
    let trial = TrialBalance::from_journal(&journal);
    assert!(trial.is_balanced(), "trial balance is off by {}", trial.imbalance());
    let tax = trial.get("5100").unwrap().debit;
    assert_eq!(tax, money("0.05"));
}

#[test]
fn unbalanced_manual_entries_are_still_rejected() {
    let mut journal = Journal::new(chart());
    let error = journal
        .record("bad", vec![Posting::new("5000", money("0.01"))])
        .unwrap_err();
    assert!(matches!(error, JournalError::Unbalanced { .. }));
    assert!(journal.entries().is_empty());
}
