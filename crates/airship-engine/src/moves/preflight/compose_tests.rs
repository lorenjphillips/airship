use super::*;
#[test]
fn runtime_prompts_and_project_substrings_cannot_match_shared_stacks() {
    let containers = vec![
        json!({"Config":{"Labels":{"com.docker.compose.project":"synthetic","com.docker.compose.project.working_dir":"/synthetic/stack"}}}),
    ];
    for process in [
        json!({"argv":["synthetic-runtime","--prompt","docker compose -p synthetic up"]}),
        json!({"argv":["docker","compose","-p","synthetic-other","up"]}),
    ] {
        assert!(
            compose_projects(Path::new("/synthetic/workspace"), &[process], &containers)
                .1
                .is_empty()
        );
    }
    let process = json!({"argv":["docker","compose","up"],"cwd":"/synthetic/stack"});
    assert_eq!(
        compose_projects(Path::new("/synthetic/workspace"), &[process], &containers).1,
        vec!["synthetic"]
    );
}
