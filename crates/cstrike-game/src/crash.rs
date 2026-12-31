//! A panic, on any thread, stops the game with a window saying why: the launcher starts it with
//! no console, and a half-dead game (a renderer thread gone) is worse than none. The message
//! still goes to the log first. A plugin's is not the game's, in what the game runs of it
//! ([`cs_plugin::note_panic`]) or on a thread of its own ([`crate::loader::note_panic`]): the
//! game goes on without the plugin.

pub fn watch() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        if !cs_plugin::note_panic(info) && !crate::loader::note_panic(info) {
            stop(&cs_plugin::panic_text(info));
        }
    }));
}

/// The game ends here, `why` in a window.
pub fn stop(why: &str) -> ! {
    log::error!("{why}");
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("Counter-Strike 1.6 crashed").set_description(why).set_buttons(rfd::MessageButtons::Ok).show();
    std::process::exit(101)
}
