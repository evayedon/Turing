pub(crate) fn assert_workbench_only_permission(
    permissions: &str,
    identifier: &str,
    module: &str,
    expected_count: usize,
) {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let capabilities = config["app"]["security"]["capabilities"]
        .as_array()
        .unwrap();
    let allowed = capabilities
        .iter()
        .filter(|cap| {
            cap["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|permission| permission == identifier)
        })
        .map(|cap| cap["identifier"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(allowed, ["workspace-editor"]);

    let declaration = permissions
        .lines()
        .find_map(|line| line.strip_prefix("commands.allow = "))
        .unwrap();
    let commands: Vec<String> = serde_json::from_str(declaration).unwrap();
    let registered = include_str!("main.rs")
        .lines()
        .filter_map(|line| line.trim().strip_prefix(module)?.strip_suffix(','))
        .collect::<Vec<_>>();
    assert_eq!(commands, registered);
    assert_eq!(commands.len(), expected_count);
}
