use gakode_contracts::CommandDef;
use gakode_policy::expand_command;

#[test]
fn args_and_arguments_expand_to_the_whole_string() {
    let def = CommandDef {
        name: "review".to_string(),
        description: "Review a PR".to_string(),
        body: "Review $ARGS using $ARGUMENTS as context.".to_string(),
    };
    let out = expand_command(&def, "pr 42");
    assert_eq!(out, "Review pr 42 using pr 42 as context.");
}

#[test]
fn positional_placeholders_expand() {
    let def = CommandDef {
        name: "rename".to_string(),
        description: "Rename a file".to_string(),
        body: "git mv $1 $ARG2".to_string(),
    };
    let out = expand_command(&def, "old.rs new.rs");
    assert_eq!(out, "git mv old.rs new.rs");
}

#[test]
fn missing_positional_placeholder_expands_to_empty() {
    let def = CommandDef {
        name: "echo".to_string(),
        description: "Echo one argument".to_string(),
        body: "echo [$1]".to_string(),
    };
    let out = expand_command(&def, "");
    assert_eq!(out, "echo []");
}
