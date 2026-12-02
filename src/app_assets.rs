use std::borrow::Cow;

use gpui_kit::{AssetSource, SharedString, assets};

assets::icon_assets!(
    ExtraIcons,
    [
        ListFilter,
        Code,
        Library,
        Clock,
        FlaskConical,
        Terminal,
        Copy,
        Lock,
        LockOpen,
        Cloud,
        CloudUpload,
        Layers,
        Server,
        User,
        UserPlus,
        Users,
        Braces,
        Monitor,
        PanelTop,
        Keyboard,
        Download
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if path == "prestman-logo.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/prestman-logo.png"
            ))));
        }
        if path == "prestman-mark.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/prestman-mark.svg"
            ))));
        }
        if let Some(icon) = ExtraIcons.load(path)? {
            return Ok(Some(icon));
        }
        assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut paths = assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        if "prestman-logo.png".starts_with(path) {
            paths.push("prestman-logo.png".into());
        }
        if "prestman-mark.svg".starts_with(path) {
            paths.push("prestman-mark.svg".into());
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_workspace_icons() -> anyhow::Result<()> {
        for name in [
            assets::IconName::ListFilter,
            assets::IconName::Code,
            assets::IconName::Library,
            assets::IconName::Clock,
            assets::IconName::FlaskConical,
            assets::IconName::Terminal,
            assets::IconName::PanelLeft,
            assets::IconName::Copy,
            assets::IconName::Lock,
            assets::IconName::LockOpen,
            assets::IconName::Cloud,
            assets::IconName::CloudUpload,
            assets::IconName::Layers,
            assets::IconName::Server,
            assets::IconName::User,
            assets::IconName::UserPlus,
            assets::IconName::Users,
            assets::IconName::Braces,
            assets::IconName::Monitor,
            assets::IconName::PanelTop,
            assets::IconName::ArrowLeft,
            assets::IconName::RefreshCw,
            assets::IconName::SquareTerminal,
            assets::IconName::CircleCheck,
            assets::IconName::Settings2,
            assets::IconName::Settings,
            assets::IconName::LayoutDashboard,
            assets::IconName::Palette,
            assets::IconName::Keyboard,
            assets::IconName::Download,
            assets::IconName::Check,
            assets::IconName::Close,
        ] {
            assert!(AppAssets.load(&name.path())?.is_some());
        }
        assert!(AppAssets.load("prestman-logo.png")?.is_some());
        assert!(AppAssets.load("prestman-mark.svg")?.is_some());
        Ok(())
    }
}
