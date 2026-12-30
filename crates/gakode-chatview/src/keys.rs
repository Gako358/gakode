use gakode_core::Mods;

pub fn no_mods(m: &Mods) -> bool {
    !m.ctrl && !m.alt && !m.shift && !m.logo
}

pub fn ctrl_only(m: &Mods) -> bool {
    m.ctrl && !m.alt && !m.shift && !m.logo
}

pub fn no_ctrl_alt_logo(m: &Mods) -> bool {
    !m.ctrl && !m.alt && !m.logo
}
