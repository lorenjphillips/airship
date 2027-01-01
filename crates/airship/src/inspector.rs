#[cfg(not(test))]
pub(crate) use airship_engine::host::process::NativeProcessInspector;

#[cfg(test)]
pub(crate) use local::NativeProcessInspector;

#[cfg(test)]
mod local {
    use airship_engine::host::process::{
        self, BoundaryProcess, ProcessInspector, ProcessMetadata, ProcessSnapshot,
    };
    use std::io;

    pub(crate) struct NativeProcessInspector;

    fn parent(pid: u32, native: u32) -> u32 {
        if pid == std::process::id() { 1 } else { native }
    }

    impl ProcessInspector for NativeProcessInspector {
        fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
            let mut snapshot = process::NativeProcessInspector.inspect(pid)?;
            snapshot.parent_pid = parent(pid, snapshot.parent_pid);
            Ok(snapshot)
        }
        fn inspect_metadata(&self, pid: u32) -> io::Result<ProcessMetadata> {
            process::NativeProcessInspector.inspect_metadata(pid)
        }
        fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
            let mut boundary = process::NativeProcessInspector.inspect_boundary(pid)?;
            boundary.parent_pid = parent(pid, boundary.parent_pid);
            Ok(boundary)
        }
    }

    #[test]
    fn test_callers_stop_at_the_test_process_not_the_login_session()
    -> Result<(), Box<dyn std::error::Error>> {
        use airship_engine::identity::{self, ManagedRoots, PeerCredentials, Principal};
        let own = NativeProcessInspector.inspect(std::process::id())?;
        let caller = identity::verify_local(
            PeerCredentials {
                uid: own.identity.uid,
                gid: own.gid,
                pid: Some(own.identity.pid),
            },
            &NativeProcessInspector,
            &ManagedRoots {
                lookup: None,
                origin_host: "fixture",
                owner_uid: own.identity.uid,
                roots: &[],
            },
        )?;
        assert!(matches!(caller.principal(), Principal::External { .. }));
        assert_eq!(caller.evidence()?.ancestry, [own]);
        Ok(())
    }
}
