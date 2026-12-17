-- Minimal config for the bench's nested test desktop: one output filling the
-- window it runs in, nothing decorative, no autostart, no keybinds.
hl.monitor({ output = "", mode = "preferred", position = "auto", scale = "1" })
hl.config({
    general = { gaps_in = 0, gaps_out = 0, border_size = 0 },
    decoration = { rounding = 0, shadow = { enabled = false }, blur = { enabled = false } },
    animations = { enabled = false },
    misc = { disable_hyprland_logo = true, disable_splash_rendering = true },
})
