import { addons } from "storybook/manager-api";

// Storybook's manager chrome binds single-letter shortcuts (a, s, d, /, ...) directly on
// keydown, which can collide with a screen reader's own quick-nav keys (VoiceOver's QuickNav,
// single-letter web rotor jumps). This site is meant to be read with a screen reader, so the
// manager's own shortcuts are turned off here; every action they covered (search, panel toggle,
// sidebar toggle, fullscreen) is still reachable from the toolbar and sidebar by mouse, Tab and
// a screen reader's own navigation. This is this build's one mitigation for the a11y concern
// flagged in the design task's report: Storybook's own chrome, not cake's pages, is what was
// not built with a screen reader in mind.
addons.setConfig({ enableShortcuts: false });
