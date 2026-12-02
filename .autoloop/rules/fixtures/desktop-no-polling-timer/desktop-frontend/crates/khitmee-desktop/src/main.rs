fn poll_background_replies(timer: &slint::Timer, replies: std::sync::mpsc::Receiver<String>) {
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(30), move || {
        if let Ok(reply) = replies.try_recv() {
            apply_reply(reply);
        }
    });
}
