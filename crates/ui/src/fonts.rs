use std::borrow::Cow;

use gpui_kit::App;

const FILES: [&[u8]; 5] = [
    include_bytes!("../assets/fonts/Pretendard-Regular.otf"),
    include_bytes!("../assets/fonts/Pretendard-Medium.otf"),
    include_bytes!("../assets/fonts/Pretendard-SemiBold.otf"),
    include_bytes!("../assets/fonts/Pretendard-Bold.otf"),
    include_bytes!("../assets/fonts/D2Coding-Regular.ttf"),
];

/// Loads the fonts that come with the app. Without them the app still works
/// with the fonts of Windows, so a failure is not fatal.
pub(crate) fn load(cx: &App) {
    let files = FILES.into_iter().map(Cow::Borrowed).collect();
    if let Err(error) = cx.text_system().add_fonts(files) {
        eprintln!("could not load the app's fonts: {error}");
    }
}
