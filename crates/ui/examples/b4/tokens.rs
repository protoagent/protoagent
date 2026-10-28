//! B4 tokens, one to one with `:root` in docs/ui/mockup/b4.html (rules: docs/ui/SYSTEM.md).
//! Components read only these; a literal colour or size elsewhere is a bug.

use iced::{font, Color, Font};

const fn hex(v: u32) -> Color {
    Color {
        r: ((v >> 16) & 0xff) as f32 / 255.0,
        g: ((v >> 8) & 0xff) as f32 / 255.0,
        b: (v & 0xff) as f32 / 255.0,
        a: 1.0,
    }
}
const fn white(a: f32) -> Color {
    Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a,
    }
}

// surfaces
pub const PAGE: Color = hex(0x0c0c0d);
pub const CANVAS: Color = hex(0x111113);
pub const RAISED: Color = hex(0x18191b);
pub const OVERLAY: Color = hex(0x212225);
pub const HOVER: Color = white(0.04);
pub const LINE: Color = hex(0x2e3135);
pub const LINE_2: Color = hex(0x363a3f);
pub const DECOR: Color = hex(0x5a6169);
pub const SCRIM: Color = Color {
    r: 0.02,
    g: 0.02,
    b: 0.024,
    a: 0.6,
};

// text: never dimmer than FG_3
pub const FG: Color = hex(0xedeef0);
pub const FG_2: Color = hex(0xb0b4ba);
pub const FG_3: Color = hex(0x8b8d98);

// state: the only hues; _T text on dark, _B tint behind
pub const RUN: Color = hex(0x0090ff);
pub const RUN_T: Color = hex(0x70b8ff);
pub const WAIT: Color = hex(0xffc53d);
pub const WAIT_T: Color = hex(0xffca16);
pub const WAIT_B: Color = hex(0x302008);
pub const READY: Color = hex(0xf76b15);
pub const READY_T: Color = hex(0xff801f);
pub const ERR: Color = hex(0xe5484d);
pub const ERR_T: Color = hex(0xff9592);
pub const ERR_B: Color = hex(0x3b1219);
pub const DONE: Color = hex(0x696e77);
pub const OK: Color = hex(0x30a46c);

// terminal
pub const TERM_BG: Color = hex(0x0b0b0c);
pub const TERM_FG: Color = hex(0xe6e6e6);
pub const TERM_ASK: Color = hex(0x15120a);

// GitHub palette: only inside PR components (SYSTEM.md § 1a)
pub const GH_OPEN: Color = hex(0x3fb950);
pub const GH_MERGED: Color = hex(0xab7df8);
pub const GH_CLOSED: Color = hex(0xf85149);
pub const GH_DRAFT: Color = hex(0x9198a1);
pub const GH_PENDING: Color = hex(0xd29922);

// diff
pub const POS: Color = hex(0x6cc596);
pub const NEG: Color = hex(0xd99a9a);

// type: 4 sizes, 2 weights
pub const T_META: f32 = 12.0;
pub const T_BODY: f32 = 13.0;
pub const T_TITLE: f32 = 15.0;
pub const T_PAGE: f32 = 20.0;
pub const SANS: Font = Font::with_name("Geist");
pub const SEMI: Font = Font {
    weight: font::Weight::Semibold,
    ..SANS
};
pub const MONO: Font = Font::with_name("JetBrains Mono");
pub const MONO_SEMI: Font = Font {
    weight: font::Weight::Bold,
    ..MONO
};

// space, radius, size
pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
pub const S5: f32 = 24.0;
pub const R_S: f32 = 4.0;
pub const R_M: f32 = 6.0;
pub const R_L: f32 = 10.0;
pub const R_PILL: f32 = 999.0;
pub const H_CTL: f32 = 28.0;
pub const H_CTL_S: f32 = 24.0;
pub const H_ROW_C: f32 = 32.0;
pub const H_ROW: f32 = 52.0;
