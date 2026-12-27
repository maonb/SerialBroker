//! Shared command registry for menu bar, Command Palette, and shortcuts.

/// Executable GUI commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiCommand {
    ToggleConnect,
    NewSession,
    EditCurrentSession,
    RefreshPorts,
    ToggleSidebar,
    ToggleDock,
    ToggleFocusMode,
    OpenVirtualPorts,
    ActivateAllVports,
    DeactivateAllVports,
    FindInTerminal,
    ClearTerminal,
    ToggleLineWrap,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    FixPermissions,
    OpenSettings,
    ExportDiagnostics,
    OpenCommandPalette,
}

/// Metadata for a command shown in menus and Command Palette.
#[derive(Debug, Clone, Copy)]
pub struct CommandInfo {
    pub cmd: GuiCommand,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub category: &'static str,
}

/// Static list of all registered commands.
pub const ALL_COMMANDS: &[CommandInfo] = &[
    CommandInfo {
        cmd: GuiCommand::ToggleConnect,
        label: "Connect / Disconnect",
        shortcut: "Ctrl+Shift+O",
        category: "Session",
    },
    CommandInfo {
        cmd: GuiCommand::NewSession,
        label: "New Session...",
        shortcut: "Ctrl+Shift+N",
        category: "Session",
    },
    CommandInfo {
        cmd: GuiCommand::EditCurrentSession,
        label: "Edit Current Session...",
        shortcut: "Ctrl+Shift+E",
        category: "Session",
    },
    CommandInfo {
        cmd: GuiCommand::RefreshPorts,
        label: "Refresh Serial Ports",
        shortcut: "",
        category: "Ports",
    },
    CommandInfo {
        cmd: GuiCommand::ToggleSidebar,
        label: "Toggle Sidebar",
        shortcut: "Ctrl+B",
        category: "View",
    },
    CommandInfo {
        cmd: GuiCommand::ToggleDock,
        label: "Toggle Bottom Dock",
        shortcut: "Ctrl+J",
        category: "View",
    },
    CommandInfo {
        cmd: GuiCommand::ToggleFocusMode,
        label: "Toggle Focus Mode",
        shortcut: "F11",
        category: "View",
    },
    CommandInfo {
        cmd: GuiCommand::OpenVirtualPorts,
        label: "Show Virtual Ports",
        shortcut: "",
        category: "Virtual Ports",
    },
    CommandInfo {
        cmd: GuiCommand::ActivateAllVports,
        label: "Activate All Virtual Ports",
        shortcut: "",
        category: "Virtual Ports",
    },
    CommandInfo {
        cmd: GuiCommand::DeactivateAllVports,
        label: "Deactivate All Virtual Ports",
        shortcut: "",
        category: "Virtual Ports",
    },
    CommandInfo {
        cmd: GuiCommand::FindInTerminal,
        label: "Find in Terminal",
        shortcut: "Ctrl+F",
        category: "Terminal",
    },
    CommandInfo {
        cmd: GuiCommand::ClearTerminal,
        label: "Clear Terminal",
        shortcut: "Ctrl+Shift+K",
        category: "Terminal",
    },
    CommandInfo {
        cmd: GuiCommand::ToggleLineWrap,
        label: "Toggle Line Wrap",
        shortcut: "Alt+Z",
        category: "Terminal",
    },
    CommandInfo {
        cmd: GuiCommand::ZoomIn,
        label: "Terminal Zoom In",
        shortcut: "Ctrl+=",
        category: "Terminal",
    },
    CommandInfo {
        cmd: GuiCommand::ZoomOut,
        label: "Terminal Zoom Out",
        shortcut: "Ctrl+-",
        category: "Terminal",
    },
    CommandInfo {
        cmd: GuiCommand::ResetZoom,
        label: "Reset Terminal Font Size",
        shortcut: "Ctrl+0",
        category: "Terminal",
    },
    CommandInfo {
        cmd: GuiCommand::FixPermissions,
        label: "Fix Serial Port Permissions (sudo)...",
        shortcut: "",
        category: "Tools",
    },
    CommandInfo {
        cmd: GuiCommand::OpenSettings,
        label: "Open Settings...",
        shortcut: "Ctrl+,",
        category: "Tools",
    },
    CommandInfo {
        cmd: GuiCommand::ExportDiagnostics,
        label: "Export Diagnostics Bundle",
        shortcut: "",
        category: "Tools",
    },
];

/// Filter commands by case-insensitive substring match against label or category.
pub fn filter_commands(query: &str) -> Vec<&'static CommandInfo> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return ALL_COMMANDS.iter().collect();
    }
    ALL_COMMANDS
        .iter()
        .filter(|c| c.label.to_lowercase().contains(&q) || c.category.to_lowercase().contains(&q))
        .collect()
}
