/// rule: INV.RUNTIME.V13-INFOBASE-EXPORTS
#[test]
#[cfg_attr(not(unix), ignore = "host capability Unix FIFO")]
fn medium_export_file_receipt_rejects_a_fifo_without_a_writer() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        use std::process::Command;
        use std::sync::mpsc;
        use std::time::Duration;

        // При блокирующем открытии FIFO без писателя адаптер не вернёт отказ.
        let (completed, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            super::tests::check_file_refusals(
                |path| assert!(Command::new("mkfifo").arg(path).status().unwrap().success()),
                "regular file",
                |path| assert!(path.symlink_metadata().unwrap().file_type().is_fifo()),
            );
            completed.send(()).unwrap();
        });

        assert_ne!(
            result.recv_timeout(Duration::from_secs(30)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "export did not reject a FIFO without a writer"
        );
        worker.join().unwrap();
    }
}
