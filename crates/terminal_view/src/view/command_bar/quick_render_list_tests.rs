use super::*;

fn command_item(command: QuickCommand) -> QuickCommandListItem {
    QuickCommandListItem::Command {
        group_index: 0,
        command_index: 0,
        command,
    }
}

#[test]
fn command_rows_keep_a_fixed_height_regardless_of_name_and_description() {
    let mut named = QuickCommand::new("ls".to_string());
    named.name = Some("List files".to_string());
    let mut described = QuickCommand::new("ls".to_string());
    described.name = Some("List files".to_string());
    described.description = Some("List directory contents".to_string());

    for command in [QuickCommand::new("ls".to_string()), named, described] {
        assert_eq!(
            QUICK_COMMAND_BASE_ROW_HEIGHT,
            command_item(command).height()
        );
    }
}
