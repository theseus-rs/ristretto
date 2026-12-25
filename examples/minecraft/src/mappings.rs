//! Parser for Mojang's official `ProGuard` `client_mappings` (`client.txt`).
//!
//! Used by the integration test to resolve obfuscated `Minecraft` / `TitleScreen` class, field,
//! and method names across obfuscated releases (such as `1.21.11`), while falling back cleanly
//! to unobfuscated names on newer releases that ship unobfuscated bytecode.

/// Resolved JVM internal names and descriptors needed to inspect the active screen and trigger
/// an authentic in-game `Minecraft.stop()` shutdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MinecraftClientSymbols {
    /// Internal class name of `net.minecraft.client.Minecraft` (e.g. `"gfj"` or
    /// `"net/minecraft/client/Minecraft"`).
    pub(crate) minecraft_class: String,
    /// Static field name of `Minecraft.instance` (e.g. `"A"` or `"instance"`).
    pub(crate) instance_field: String,
    /// Field name of `Minecraft.screen` (e.g. `"x"` or `"screen"`).
    pub(crate) screen_field: String,
    /// Method name + JVM descriptor for `Minecraft.stop()` (e.g. `"u()V"` or `"stop()V"`).
    pub(crate) stop_method: String,
    /// Internal class name of `net.minecraft.client.gui.screens.TitleScreen`.
    pub(crate) title_screen_class: String,
    /// Optional internal class name of `net.minecraft.client.gui.screens.AccessibilityOnboardingScreen`.
    pub(crate) onboarding_screen_class: Option<String>,
}

impl MinecraftClientSymbols {
    /// Returns unobfuscated symbol names (used for unobfuscated releases without `client_mappings`).
    pub(crate) fn unobfuscated() -> Self {
        Self {
            minecraft_class: "net/minecraft/client/Minecraft".to_string(),
            instance_field: "instance".to_string(),
            screen_field: "screen".to_string(),
            stop_method: "stop()V".to_string(),
            title_screen_class: "net/minecraft/client/gui/screens/TitleScreen".to_string(),
            onboarding_screen_class: Some(
                "net/minecraft/client/gui/screens/AccessibilityOnboardingScreen".to_string(),
            ),
        }
    }

    /// Parses Mojang's `ProGuard` `client.txt` mapping file and extracts `Minecraft` and
    /// `TitleScreen` obfuscated symbols.
    pub(crate) fn parse_proguard(content: &str) -> Result<Self, String> {
        let mut minecraft_class: Option<String> = None;
        let mut instance_field: Option<String> = None;
        let mut screen_field: Option<String> = None;
        let mut stop_name: Option<String> = None;
        let mut title_screen_class: Option<String> = None;
        let mut onboarding_screen_class: Option<String> = None;
        let mut in_minecraft_class = false;

        for raw_line in content.lines() {
            let trimmed_end = raw_line.trim_end();
            if trimmed_end.is_empty() || trimmed_end.starts_with('#') {
                continue;
            }

            if !raw_line.starts_with(' ') && !raw_line.starts_with('\t') {
                // Class mapping line: `original.Class -> obfuscated:`
                in_minecraft_class = false;
                let line = trimmed_end.trim_end_matches(':');
                let Some((original, obfuscated)) = line.split_once(" -> ") else {
                    continue;
                };
                let obf_internal = obfuscated.trim().replace('.', "/");
                match original.trim() {
                    "net.minecraft.client.Minecraft" => {
                        minecraft_class = Some(obf_internal);
                        in_minecraft_class = true;
                    }
                    "net.minecraft.client.gui.screens.TitleScreen" => {
                        title_screen_class = Some(obf_internal);
                    }
                    "net.minecraft.client.gui.screens.AccessibilityOnboardingScreen" => {
                        onboarding_screen_class = Some(obf_internal);
                    }
                    _ => {}
                }
                continue;
            }

            if !in_minecraft_class {
                continue;
            }

            // Member mapping line inside `Minecraft`:
            //   `    net.minecraft.client.gui.screens.Screen screen -> z`
            //   `    2345:2348:void stop() -> p`
            //   `    2345:2348:void stop():42:45 -> p`
            let member = trimmed_end.trim();
            let Some((left, right)) = member.split_once(" -> ") else {
                continue;
            };
            let obf_member = right.trim();
            let left_without_lines = strip_line_numbers(left.trim());
            let Some((ty, raw_sig)) = left_without_lines.split_once(' ') else {
                continue;
            };
            // Strip optional trailing ProGuard/R8 `:origStart[:origEnd]` suffix.
            let sig = raw_sig.split_once(':').map_or(raw_sig, |(s, _)| s);

            if sig == "instance" && ty == "net.minecraft.client.Minecraft" {
                instance_field = Some(obf_member.to_string());
            } else if sig == "screen" && ty == "net.minecraft.client.gui.screens.Screen" {
                screen_field = Some(obf_member.to_string());
            } else if sig == "stop()" && ty == "void" {
                stop_name = Some(obf_member.to_string());
            }
        }

        let minecraft_class = minecraft_class
            .ok_or_else(|| "client_mappings missing net.minecraft.client.Minecraft".to_string())?;
        let instance_field = instance_field
            .ok_or_else(|| "client_mappings missing Minecraft.instance field".to_string())?;
        let screen_field = screen_field
            .ok_or_else(|| "client_mappings missing Minecraft.screen field".to_string())?;
        let stop_name =
            stop_name.ok_or_else(|| "client_mappings missing Minecraft.stop()".to_string())?;
        let title_screen_class = title_screen_class.ok_or_else(|| {
            "client_mappings missing net.minecraft.client.gui.screens.TitleScreen".to_string()
        })?;

        Ok(Self {
            stop_method: format!("{stop_name}()V"),
            minecraft_class,
            instance_field,
            screen_field,
            title_screen_class,
            onboarding_screen_class,
        })
    }
}

fn strip_line_numbers(member_left: &str) -> &str {
    // ProGuard method lines begin with `<start>:<end>:` (digits and colons).
    let Some((first, rest)) = member_left.split_once(':') else {
        return member_left;
    };
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return member_left;
    }
    let Some((second, remainder)) = rest.split_once(':') else {
        return member_left;
    };
    if second.is_empty() || !second.bytes().all(|b| b.is_ascii_digit()) {
        return member_left;
    }
    remainder
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proguard_client_mappings() -> Result<(), String> {
        let sample = "\
# compiler: R8
net.minecraft.client.Minecraft -> gfj:
# {\"fileName\":\"Minecraft.java\",\"id\":\"sourceFile\"}
    net.minecraft.client.Minecraft instance -> A
    net.minecraft.client.gui.screens.Screen screen -> x
    2568:2568:net.minecraft.client.Minecraft getInstance() -> V
    1659:1660:void stop() -> u
    2500:2505:void stop(boolean) -> q
net.minecraft.client.gui.screens.AccessibilityOnboardingScreen -> gqu:
    97:100:void onClose() -> aX_
net.minecraft.client.gui.screens.TitleScreen -> gsd:
    10:20:void init() -> a
";
        let symbols = MinecraftClientSymbols::parse_proguard(sample)?;
        assert_eq!(symbols.minecraft_class, "gfj");
        assert_eq!(symbols.instance_field, "A");
        assert_eq!(symbols.screen_field, "x");
        assert_eq!(symbols.stop_method, "u()V");
        assert_eq!(symbols.title_screen_class, "gsd");
        assert_eq!(symbols.onboarding_screen_class.as_deref(), Some("gqu"));
        Ok(())
    }

    #[test]
    fn parses_proguard_with_trailing_original_line_ranges() -> Result<(), String> {
        let sample = "\
net.minecraft.client.Minecraft -> gfj:
    net.minecraft.client.Minecraft instance -> A
    net.minecraft.client.gui.screens.Screen screen -> x
    1659:1660:void stop():42:43 -> u
net.minecraft.client.gui.screens.TitleScreen -> gsd:
";
        let symbols = MinecraftClientSymbols::parse_proguard(sample)?;
        assert_eq!(symbols.stop_method, "u()V");
        Ok(())
    }

    #[test]
    fn returns_error_when_required_symbol_missing() {
        let incomplete = "net.minecraft.client.Minecraft -> fgo:\n    1:1:void stop() -> p\n";
        assert!(MinecraftClientSymbols::parse_proguard(incomplete).is_err());
    }
}
