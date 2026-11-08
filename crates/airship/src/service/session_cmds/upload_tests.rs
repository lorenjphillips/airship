use super::*;
#[test]
fn duplicate_names_keep_the_suffix_and_directory_name() -> Result<(), Box<dyn std::error::Error>> {
    let names = vec!["sample.txt".into(), "sample (2).txt".into()];
    assert_eq!(
        upload_name(Path::new("/fixture/sample.txt"), false, &names)
            .map_err(|e| io::Error::other(e.message))?,
        "sample (3).txt"
    );
    assert_eq!(
        upload_name(Path::new("/fixture/sample.txt"), true, &names)
            .map_err(|e| io::Error::other(e.message))?,
        "sample.txt (2)"
    );
    Ok(())
}
