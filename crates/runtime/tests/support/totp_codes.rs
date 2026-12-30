//! TOTP codes for tests.

/// A code of `secret` that no test took yet: a code works once. There are
/// three at a time, for the step before, now and after.
pub fn next_code(secret: &[u8]) -> String {
    use std::sync::Mutex;
    static TAKEN: Mutex<Vec<(Vec<u8>, u64)>> = Mutex::new(Vec::new());
    loop {
        let step = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() / 30;
        let mut taken = TAKEN.lock().unwrap();
        for step in [step, step + 1, step - 1] {
            let code = (secret.to_vec(), step);
            if !taken.contains(&code) {
                taken.push(code);
                return pylon_auth::totp::compute_at(secret, step * 30);
            }
        }
        drop(taken);
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}
