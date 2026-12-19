# Ristretto SwingSet Example

Clean-room Apache-2.0 / MIT Swing showcase running unmodified OpenJDK Swing, AWT, and Java2D
inside Ristretto's pure-Rust JVM (`winit` + `wgpu` on desktop, `VirtualDisplayBackend` in tests).

## Features Demonstrated

- Menu bar with live **Look & Feel** switching (Metal, Nimbus, Cross-Platform, System) and themes
- **Internal Frames** (`JDesktopPane` + `JInternalFrame`)
- **Buttons** (`JButton`, `JToggleButton`, `JCheckBox`, `JRadioButton`, `ButtonGroup`)
- **Color Chooser** (`JColorChooser`)
- **ComboBox** (`JComboBox`)
- **File Chooser** (`JFileChooser`)
- **HTML / Rich Text** (`JEditorPane` + `JTextPane`)
- **List & ScrollPane** (`JList` + `JScrollPane`)
- **Option Panes** (`JOptionPane` Info, Warning, Confirm, Input dialogs)
- **Progress & Sliders** (`JProgressBar` + `JSlider`)
- **Split Pane** (`JSplitPane`)
- **Table** (`JTable` with `DefaultTableModel`)
- **Tree & Java2D** (`JTree` + animated `Graphics2D` canvas + optional `javax.sound.sampled` chime)

## Running

```shell
# Desktop Swing window (default)
cargo run --release -p swingset

# Launch inside Ristretto AppletViewer (JApplet mode)
cargo run --release -p swingset -- --applet

# Launch via Ristretto Java Web Start (JNLP mode)
cargo run --release -p swingset -- --jnlp
```

## Running Automated Virtual-Display Tests

```shell
cargo test --profile release-tests -p swingset
```
