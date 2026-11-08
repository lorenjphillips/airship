use super::*;
#[test]
fn rename_remaps_nested_launch_paths() {
    let mut value = json!({"argv":["/fixture/units/old/launch/runner"],"env":{"AIRSHIP_UNIT_DIR":"/fixture/units/old/launch"},"other":4});
    remap(&mut value, "/fixture/units/old", "/fixture/units/new");
    assert_eq!(value["argv"][0], "/fixture/units/new/launch/runner");
    assert_eq!(
        value["env"]["AIRSHIP_UNIT_DIR"],
        "/fixture/units/new/launch"
    );
    assert_eq!(value["other"], 4);
}
