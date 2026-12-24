use super::order_transfer_plans;
use crate::transfer::{TransferTableAction, TransferTablePlan};

fn plan(table: &str, dependencies: &[&str]) -> TransferTablePlan {
    TransferTablePlan {
        source_table: table.into(),
        target_table: table.into(),
        action: TransferTableAction::Append,
        create_sql: None,
        columns: Vec::new(),
        key_columns: Vec::new(),
        dependencies: dependencies.iter().map(|name| name.to_string()).collect(),
        warnings: Vec::new(),
    }
}

#[test]
fn transfer_plan_orders_parent_tables_before_children() {
    let plans = vec![plan("orders", &["users"]), plan("users", &[])];

    let ordered = order_transfer_plans(plans).expect("acyclic plan");
    let names = ordered
        .iter()
        .map(|plan| plan.source_table.as_str())
        .collect::<Vec<_>>();

    assert_eq!(names, ["users", "orders"]);
}

#[test]
fn transfer_plan_rejects_foreign_key_cycles() {
    let plans = vec![plan("a", &["b"]), plan("b", &["a"])];

    let error = order_transfer_plans(plans).expect_err("cycle must fail");

    assert!(error.message.contains("circular foreign-key"));
}

#[test]
fn transfer_plan_ignores_dependencies_outside_selection() {
    let plans = vec![plan("orders", &["users"]), plan("audit", &[])];

    let ordered = order_transfer_plans(plans).expect("external dependency is not part of order");

    assert_eq!(ordered.len(), 2);
}
