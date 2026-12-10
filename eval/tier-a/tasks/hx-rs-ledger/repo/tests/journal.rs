use ledger::{
    allocate, Account, AccountKind, Chart, IncomeStatement, Invoice, InvoiceLine, Journal,
    JournalError, Money, Posting, TrialBalance,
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

#[test]
fn money_parses_and_prints() {
    assert_eq!(money("12.34").minor(), 1234);
    assert_eq!(money("-0.05").minor(), -5);
    assert_eq!(money("7").minor(), 700);
    assert_eq!(money("12.30").to_string(), "12.30");
    assert_eq!(money("-1.5").to_string(), "-1.50");
    assert!(Money::parse("1.234").is_err());
}

#[test]
fn allocation_is_proportional_when_it_divides_evenly() {
    let shares = allocate(money("10.00"), &[1, 1]).unwrap();
    assert_eq!(shares, vec![money("5.00"), money("5.00")]);
    let single = allocate(money("3.00"), &[7]).unwrap();
    assert_eq!(single, vec![money("3.00")]);
}

#[test]
fn unbalanced_entry_is_rejected() {
    let mut journal = Journal::new(chart());
    let error = journal
        .record("manual", vec![Posting::new("5000", money("10.00"))])
        .unwrap_err();
    match error {
        JournalError::Unbalanced { reference, by } => {
            assert_eq!(reference, "manual");
            assert_eq!(by, money("-10.00"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(journal.entries().is_empty());
}

#[test]
fn manually_balanced_entry_is_recorded() {
    let mut journal = Journal::new(chart());
    journal
        .record(
            "manual",
            vec![
                Posting::new("5000", money("10.00")),
                Posting::new("1000", money("-10.00")),
            ],
        )
        .unwrap();
    journal.validate().unwrap();
    assert_eq!(journal.entries().len(), 1);
    assert_eq!(TrialBalance::from_journal(&journal).debit_total, money("10.00"));
}

#[test]
fn invoice_with_even_tax_balances() {
    let mut journal = Journal::new(chart());
    let invoice = Invoice {
        reference: "INV-1".to_string(),
        lines: vec![
            InvoiceLine { account: "5000".to_string(), amount: money("25.00") },
            InvoiceLine { account: "5000".to_string(), amount: money("25.00") },
        ],
        tax: money("5.00"),
        tax_account: "5100".to_string(),
        payable_account: "2000".to_string(),
    };
    journal.record_invoice(&invoice).unwrap();
    journal.validate().unwrap();

    let trial = TrialBalance::from_journal(&journal);
    assert!(trial.is_balanced());
    assert_eq!(trial.debit_total, money("55.00"));
    assert_eq!(trial.credit_total, money("55.00"));

    let statement = IncomeStatement::from_journal(&journal);
    assert_eq!(statement.expenses, money("55.00"));
    assert_eq!(statement.net(), money("-55.00"));
}

#[test]
fn split_entry_with_even_weights_balances() {
    let mut journal = Journal::new(chart());
    let accounts = vec!["5000".to_string(), "5200".to_string()];
    journal
        .record_split("JAN", money("10.00"), &[1, 1], &accounts, "1000")
        .unwrap();
    journal.validate().unwrap();
    assert_eq!(journal.entries()[0].total(), Money::from_minor(0));
}

#[test]
fn empty_reports_are_zero() {
    let journal = Journal::new(chart());
    let trial = TrialBalance::from_journal(&journal);
    assert!(trial.rows.is_empty());
    assert!(trial.is_balanced());
    assert_eq!(IncomeStatement::from_journal(&journal).net(), Money::from_minor(0));
}
