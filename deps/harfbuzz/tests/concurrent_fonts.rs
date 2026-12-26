use harfbuzz::{
    hb_face_get_empty, hb_font_create, hb_font_destroy, hb_font_get_empty, hb_font_get_face,
};
use std::sync::Barrier;

#[test]
fn independent_fonts_can_use_the_default_functions_concurrently() {
    // hb_font_create installs the shared OpenType functions even when
    // each thread owns only its own font. Do not depend on installed fonts.
    let start = Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let face = unsafe { hb_face_get_empty() };
                start.wait();
                for _ in 0..2000 {
                    // Only the immutable empty face and the library's
                    // function table are shared across these threads.
                    unsafe {
                        let font = hb_font_create(face);
                        assert!(!font.is_null());
                        assert_ne!(font, hb_font_get_empty());
                        assert_eq!(hb_font_get_face(font), face);
                        hb_font_destroy(font);
                    }
                }
            });
        }
    });
}
