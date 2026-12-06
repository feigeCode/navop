use super::*;

fn summary(filter: QuickGroupFilter) -> QuickGroupSummary {
    QuickGroupSummary {
        filter,
        label: String::new(),
        color: None,
        count: 0,
    }
}

fn all_groups() -> Vec<QuickGroupSummary> {
    vec![
        summary(QuickGroupFilter::All),
        summary(QuickGroupFilter::Ungrouped),
        summary(QuickGroupFilter::Group("日志".to_string())),
    ]
}

#[test]
fn group_filter_keeps_a_group_that_still_exists() {
    let current = QuickGroupFilter::Group("日志".to_string());

    assert_eq!(
        current,
        reconciled_quick_group_filter(&current, &all_groups())
    );
}

#[test]
fn group_filter_falls_back_to_all_when_the_group_is_gone() {
    let current = QuickGroupFilter::Group("已删除".to_string());

    assert_eq!(
        QuickGroupFilter::All,
        reconciled_quick_group_filter(&current, &all_groups())
    );
}

#[test]
fn ungrouped_filter_follows_the_same_rule() {
    let ungrouped = QuickGroupFilter::Ungrouped;
    let named_only = vec![
        summary(QuickGroupFilter::All),
        summary(QuickGroupFilter::Group("日志".to_string())),
    ];

    assert_eq!(
        ungrouped,
        reconciled_quick_group_filter(&ungrouped, &all_groups())
    );
    assert_eq!(
        QuickGroupFilter::All,
        reconciled_quick_group_filter(&ungrouped, &named_only)
    );
}

#[test]
fn all_filter_survives_an_empty_group_list() {
    let all = QuickGroupFilter::All;

    assert_eq!(all, reconciled_quick_group_filter(&all, &[]));
}
