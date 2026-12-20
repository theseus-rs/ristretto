package org.ristretto.swingset;

import java.awt.BasicStroke;
import java.awt.BorderLayout;
import java.awt.Color;
import java.awt.Component;
import java.awt.Container;
import java.awt.Dimension;
import java.awt.FlowLayout;
import java.awt.Font;
import java.awt.GradientPaint;
import java.awt.Graphics;
import java.awt.Graphics2D;
import java.awt.GridBagConstraints;
import java.awt.GridBagLayout;
import java.awt.GridLayout;
import java.awt.Insets;
import java.awt.RenderingHints;
import java.awt.Toolkit;
import java.awt.event.ActionEvent;
import java.awt.event.ActionListener;
import java.awt.geom.CubicCurve2D;
import java.awt.geom.Ellipse2D;
import java.awt.geom.RoundRectangle2D;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;
import javax.sound.sampled.AudioFormat;
import javax.sound.sampled.AudioSystem;
import javax.sound.sampled.SourceDataLine;
import javax.swing.BorderFactory;
import javax.swing.BoxLayout;
import javax.swing.ButtonGroup;
import javax.swing.DefaultListModel;
import javax.swing.JButton;
import javax.swing.JCheckBox;
import javax.swing.JCheckBoxMenuItem;
import javax.swing.JColorChooser;
import javax.swing.JComboBox;
import javax.swing.JComponent;
import javax.swing.JDesktopPane;
import javax.swing.JEditorPane;
import javax.swing.JFileChooser;
import javax.swing.JFrame;
import javax.swing.JInternalFrame;
import javax.swing.JLabel;
import javax.swing.JList;
import javax.swing.JMenu;
import javax.swing.JMenuBar;
import javax.swing.JMenuItem;
import javax.swing.JOptionPane;
import javax.swing.JPanel;
import javax.swing.JProgressBar;
import javax.swing.JRadioButton;
import javax.swing.JScrollPane;
import javax.swing.JSlider;
import javax.swing.JSplitPane;
import javax.swing.JTabbedPane;
import javax.swing.JTable;
import javax.swing.JTextArea;
import javax.swing.JTextField;
import javax.swing.JTextPane;
import javax.swing.JToggleButton;
import javax.swing.JToolBar;
import javax.swing.JTree;
import javax.swing.ListSelectionModel;
import javax.swing.SwingConstants;
import javax.swing.SwingUtilities;
import javax.swing.Timer;
import javax.swing.ToolTipManager;
import javax.swing.UIManager;
import javax.swing.WindowConstants;
import javax.swing.event.ChangeEvent;
import javax.swing.event.ChangeListener;
import javax.swing.event.ListSelectionEvent;
import javax.swing.event.ListSelectionListener;
import javax.swing.event.TreeSelectionEvent;
import javax.swing.event.TreeSelectionListener;
import javax.swing.table.DefaultTableModel;
import javax.swing.text.SimpleAttributeSet;
import javax.swing.text.StyleConstants;
import javax.swing.text.StyledDocument;
import javax.swing.tree.DefaultMutableTreeNode;

/**
 * Clean-room Ristretto SwingSet showcase (Apache-2.0 / MIT).
 *
 * <p>Exercises Swing menus, Look &amp; Feel switching, internal frames, buttons, color/file
 * choosers, combo boxes, HTML/rich text panes, lists, option panes, progress bars, scroll panes,
 * sliders, split panes, tabbed panes, tables, tooltips, trees, Java2D animations, and optional
 * audio feedback.
 */
public final class RistrettoSwingSet {
    private static volatile RistrettoSwingSet activeInstance;

    private static final String[] TAB_TITLES = {
            "Buttons",
            "Internal Frames",
            "Table",
            "Tree & Java2D",
            "Progress & Sliders",
            "List & Scroll",
            "Split Pane",
            "HTML & Text",
            "ComboBox",
            "Option Panes",
            "Color Chooser",
            "File Chooser"
    };

    private JFrame frame;
    private Component rootOwnerRef;
    private JTabbedPane tabs;
    private final boolean[] tabBuilt = new boolean[TAB_TITLES.length];
    private final JPanel[] tabPanels = new JPanel[TAB_TITLES.length];
    private final JPanel[] tabPlaceholders = new JPanel[TAB_TITLES.length];
    private final int[] tabLafGeneration = new int[TAB_TITLES.length];
    private int lafGeneration;
    private int activeTabIndex;
    private JLabel statusBar;
    private JButton primaryDemoButton;
    private boolean soundEnabled;
    private final AtomicInteger buttonClicks = new AtomicInteger(0);
    private Timer animTimer;
    private Object preferredAaHint;

    public static void main(String[] args) {
        final boolean exitOnClose = !hasArg(args, "--no-exit");
        SwingUtilities.invokeLater(new Runnable() {
            @Override
            public void run() {
                RistrettoSwingSet app = new RistrettoSwingSet();
                app.showFrame("Ristretto SwingSet", exitOnClose);
            }
        });
    }

    private static boolean hasArg(String[] args, String flag) {
        if (args == null) {
            return false;
        }
        for (String a : args) {
            if (flag.equals(a)) {
                return true;
            }
        }
        return false;
    }

    public static RistrettoSwingSet getActiveInstance() {
        return activeInstance;
    }

    public void showFrame(String title, boolean exitOnClose) {
        JFrame f = new JFrame(title);
        f.setDefaultCloseOperation(
                exitOnClose ? WindowConstants.EXIT_ON_CLOSE : WindowConstants.DISPOSE_ON_CLOSE);
        f.setJMenuBar(createMenuBar(f));
        f.setContentPane(createRootPanel(f));
        f.setSize(960, 640);
        f.setLocationRelativeTo(null);
        this.frame = f;
        f.setVisible(true);
        activeInstance = this;
    }

    public JPanel createRootPanel(final Component rootOwner) {
        this.rootOwnerRef = rootOwner;
        this.preferredAaHint = detectDesktopTextAaHint();
        JPanel root = new JPanel(new BorderLayout(0, 0));

        this.statusBar = new JLabel("Ready — Ristretto SwingSet (" + System.getProperty("java.version") + ")");
        this.statusBar.setBorder(BorderFactory.createEmptyBorder(4, 10, 4, 10));

        this.tabs = new JTabbedPane(SwingConstants.TOP);
        JPanel buttonsPanel = buildButtonsTab();
        this.tabPanels[0] = buttonsPanel;
        this.tabPlaceholders[0] = new JPanel(new BorderLayout());
        this.tabBuilt[0] = true;
        this.tabLafGeneration[0] = this.lafGeneration;
        this.activeTabIndex = 0;
        this.tabs.addTab(TAB_TITLES[0], buttonsPanel);
        for (int i = 1; i < TAB_TITLES.length; i++) {
            JPanel placeholder = new JPanel(new BorderLayout());
            this.tabPlaceholders[i] = placeholder;
            this.tabs.addTab(TAB_TITLES[i], placeholder);
            this.tabBuilt[i] = false;
        }

        this.tabs.addChangeListener(new ChangeListener() {
            @Override
            public void stateChanged(ChangeEvent e) {
                int idx = tabs.getSelectedIndex();
                if (idx >= 0) {
                    activateTab(idx);
                    if (animTimer != null) {
                        if (idx == 3) {
                            if (!animTimer.isRunning()) {
                                animTimer.start();
                            }
                        } else if (animTimer.isRunning()) {
                            animTimer.stop();
                        }
                    }
                    setStatus("Viewing tab: " + tabs.getTitleAt(idx));
                }
            }
        });

        root.add(createToolBar(), BorderLayout.NORTH);
        root.add(tabs, BorderLayout.CENTER);
        root.add(statusBar, BorderLayout.SOUTH);
        return root;
    }

    private static Object detectDesktopTextAaHint() {
        try {
            Object raw = Toolkit.getDefaultToolkit().getDesktopProperty("awt.font.desktophints");
            if (raw instanceof Map) {
                Object hint = ((Map<?, ?>) raw).get(RenderingHints.KEY_TEXT_ANTIALIASING);
                if (hint != null && !RenderingHints.VALUE_TEXT_ANTIALIAS_OFF.equals(hint)) {
                    return hint;
                }
            }
        } catch (Exception ignored) {
            // Fall back to standard antialiased text
        }
        return RenderingHints.VALUE_TEXT_ANTIALIAS_ON;
    }

    private void applyTextAntialiasing(boolean enabled) {
        Object hint = enabled ? this.preferredAaHint : RenderingHints.VALUE_TEXT_ANTIALIAS_OFF;
        UIManager.put(RenderingHints.KEY_TEXT_ANTIALIASING, hint);
        Component root = this.frame != null ? this.frame : this.tabs;
        if (root != null) {
            applyTextAaRecursive(root, hint);
            root.repaint();
        }
        for (int i = 0; i < this.tabPanels.length; i++) {
            if (i != this.activeTabIndex && this.tabPanels[i] != null) {
                applyTextAaRecursive(this.tabPanels[i], hint);
            }
        }
        setStatus("Antialiased text " + (enabled ? "enabled" : "disabled"));
    }

    private static void applyTextAaRecursive(Component comp, Object hint) {
        if (comp instanceof JComponent) {
            ((JComponent) comp).putClientProperty(RenderingHints.KEY_TEXT_ANTIALIASING, hint);
        }
        if (comp instanceof Container) {
            Component[] children = ((Container) comp).getComponents();
            for (Component child : children) {
                applyTextAaRecursive(child, hint);
            }
        }
    }

    private void activateTab(int idx) {
        if (tabs == null || idx < 0 || idx >= tabBuilt.length) {
            return;
        }
        int prev = this.activeTabIndex;
        if (prev != idx && prev >= 0 && prev < tabPlaceholders.length && tabPlaceholders[prev] != null) {
            if (tabs.getComponentAt(prev) != tabPlaceholders[prev]) {
                tabs.setComponentAt(prev, tabPlaceholders[prev]);
            }
        }
        this.activeTabIndex = idx;
        JPanel panel;
        if (!tabBuilt[idx]) {
            tabBuilt[idx] = true;
            panel = buildTabByIndex(idx);
            tabPanels[idx] = panel;
            tabLafGeneration[idx] = this.lafGeneration;
            Object currentAa = UIManager.get(RenderingHints.KEY_TEXT_ANTIALIASING);
            if (currentAa != null) {
                applyTextAaRecursive(panel, currentAa);
            }
        } else {
            panel = tabPanels[idx];
            if (panel != null && tabLafGeneration[idx] != this.lafGeneration) {
                SwingUtilities.updateComponentTreeUI(panel);
                Object currentAa = UIManager.get(RenderingHints.KEY_TEXT_ANTIALIASING);
                if (currentAa != null) {
                    applyTextAaRecursive(panel, currentAa);
                }
                tabLafGeneration[idx] = this.lafGeneration;
            }
        }
        if (panel != null && tabs.getComponentAt(idx) != panel) {
            tabs.setComponentAt(idx, panel);
        }
        if (panel != null) {
            panel.revalidate();
        }
    }

    private JPanel buildTabByIndex(int idx) {
        switch (idx) {
            case 0:
                return buildButtonsTab();
            case 1:
                return buildInternalFramesTab();
            case 2:
                return buildTableTab();
            case 3:
                return buildTreeAndJava2DTab();
            case 4:
                return buildProgressAndSlidersTab();
            case 5:
                return buildListTab();
            case 6:
                return buildSplitPaneTab();
            case 7:
                return buildHtmlAndTextTab();
            case 8:
                return buildComboBoxTab();
            case 9:
                return buildOptionPanesTab(rootOwnerRef);
            case 10:
                return buildColorChooserTab();
            case 11:
                return buildFileChooserTab();
            default:
                return new JPanel();
        }
    }

    public JMenuBar createMenuBar(final Component rootOwner) {
        JMenuBar bar = new JMenuBar();

        JMenu fileMenu = new JMenu("File");
        JMenuItem aboutItem = new JMenuItem("About Ristretto SwingSet");
        aboutItem.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                JOptionPane.showMessageDialog(
                        rootOwner,
                        "Ristretto SwingSet\nClean-room Swing & Java2D Showcase\nJava "
                                + System.getProperty("java.version"),
                        "About Ristretto SwingSet",
                        JOptionPane.INFORMATION_MESSAGE);
            }
        });
        JMenuItem exitItem = new JMenuItem("Exit");
        exitItem.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                disposeFrame();
            }
        });
        fileMenu.add(aboutItem);
        fileMenu.addSeparator();
        fileMenu.add(exitItem);
        bar.add(fileMenu);

        JMenu lafMenu = new JMenu("Look & Feel");
        for (final UIManager.LookAndFeelInfo info : UIManager.getInstalledLookAndFeels()) {
            if (!isLookAndFeelSupported(info.getClassName())) {
                continue;
            }
            JMenuItem item = new JMenuItem(info.getName());
            item.addActionListener(new ActionListener() {
                @Override
                public void actionPerformed(ActionEvent e) {
                    switchLookAndFeel(info.getClassName());
                }
            });
            lafMenu.add(item);
        }
        bar.add(lafMenu);

        JMenu optionsMenu = new JMenu("Options");
        final JCheckBoxMenuItem toolTipsItem = new JCheckBoxMenuItem("Enable ToolTips", true);
        toolTipsItem.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                ToolTipManager.sharedInstance().setEnabled(toolTipsItem.isSelected());
                setStatus("ToolTips " + (toolTipsItem.isSelected() ? "enabled" : "disabled"));
            }
        });
        final JCheckBoxMenuItem soundItem = new JCheckBoxMenuItem("Sound Feedback", false);
        soundItem.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                soundEnabled = soundItem.isSelected();
                setStatus("Sound feedback " + (soundEnabled ? "enabled" : "disabled"));
                if (soundEnabled) {
                    playChime(660.0, 90);
                }
            }
        });
        optionsMenu.add(toolTipsItem);
        optionsMenu.add(soundItem);
        bar.add(optionsMenu);

        return bar;
    }

    private JToolBar createToolBar() {
        JToolBar tb = new JToolBar();
        tb.setFloatable(false);
        String[] quickTabs = {"Buttons", "Internal Frames", "Table", "Tree & Java2D", "HTML & Text"};
        int[] indices = {0, 1, 2, 3, 7};
        for (int i = 0; i < quickTabs.length; i++) {
            final int tabIdx = indices[i];
            JButton btn = new JButton(quickTabs[i]);
            btn.setToolTipText("Jump to " + quickTabs[i]);
            btn.addActionListener(new ActionListener() {
                @Override
                public void actionPerformed(ActionEvent e) {
                    selectTab(tabIdx);
                }
            });
            tb.add(btn);
        }
        return tb;
    }

    private JPanel buildButtonsTab() {
        JPanel panel = new JPanel(new BorderLayout(12, 12));
        panel.setBorder(BorderFactory.createEmptyBorder(16, 16, 16, 16));

        JPanel top = new JPanel(new FlowLayout(FlowLayout.LEFT, 12, 8));
        top.setBorder(BorderFactory.createTitledBorder("Action & Toggle Buttons"));

        final JLabel counterLabel = new JLabel("Button clicks: 0");
        counterLabel.setFont(counterLabel.getFont().deriveFont(Font.BOLD, 14f));

        JButton primary = new JButton("Press Me!");
        primary.setToolTipText("Increments the click counter");
        primary.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                int count = buttonClicks.incrementAndGet();
                counterLabel.setText("Button clicks: " + count);
                setStatus("Clicked demo button (" + count + ")");
                if (soundEnabled) {
                    playChime(523.25, 70);
                }
            }
        });
        this.primaryDemoButton = primary;

        final JToggleButton toggle = new JToggleButton("Toggle State");
        toggle.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                setStatus("Toggle button is " + (toggle.isSelected() ? "ON" : "OFF"));
            }
        });

        JButton disabled = new JButton("Disabled");
        disabled.setEnabled(false);

        top.add(primary);
        top.add(toggle);
        top.add(disabled);
        top.add(counterLabel);

        JPanel mid = new JPanel(new GridLayout(1, 2, 16, 8));

        JPanel checks = new JPanel();
        checks.setLayout(new BoxLayout(checks, BoxLayout.Y_AXIS));
        checks.setBorder(BorderFactory.createTitledBorder("Check Boxes"));
        final JCheckBox aaCheck = new JCheckBox("Antialiased Text", true);
        aaCheck.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                applyTextAntialiasing(aaCheck.isSelected());
            }
        });
        checks.add(aaCheck);
        checks.add(new JCheckBox("Software Framebuffer", true));
        checks.add(new JCheckBox("Hardware Presentation (wgpu)", true));

        JPanel radios = new JPanel();
        radios.setLayout(new BoxLayout(radios, BoxLayout.Y_AXIS));
        radios.setBorder(BorderFactory.createTitledBorder("Radio Buttons"));
        ButtonGroup bg = new ButtonGroup();
        JRadioButton r1 = new JRadioButton("Metal Look & Feel", true);
        JRadioButton r2 = new JRadioButton("Nimbus Look & Feel");
        JRadioButton r3 = new JRadioButton("System Look & Feel");
        bg.add(r1);
        bg.add(r2);
        bg.add(r3);
        radios.add(r1);
        radios.add(r2);
        radios.add(r3);

        mid.add(checks);
        mid.add(radios);

        JPanel inputRow = new JPanel(new FlowLayout(FlowLayout.LEFT, 10, 8));
        inputRow.setBorder(BorderFactory.createTitledBorder("Text Field & ToolTip"));
        final JTextField field = new JTextField("Hello from Ristretto Swing!", 28);
        field.setToolTipText("Type any text and press Echo");
        JButton echo = new JButton("Echo");
        echo.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                setStatus("Echo: " + field.getText());
            }
        });
        inputRow.add(new JLabel("Message:"));
        inputRow.add(field);
        inputRow.add(echo);

        panel.add(top, BorderLayout.NORTH);
        panel.add(mid, BorderLayout.CENTER);
        panel.add(inputRow, BorderLayout.SOUTH);
        return panel;
    }

    private JPanel buildInternalFramesTab() {
        JPanel panel = new JPanel(new BorderLayout(8, 8));
        final JDesktopPane desktop = new JDesktopPane();
        desktop.setBackground(new Color(0x2D, 0x4A, 0x6A));

        final AtomicInteger frameNum = new AtomicInteger(0);
        addInternalFrame(desktop, frameNum.incrementAndGet(), 24, 24);
        addInternalFrame(desktop, frameNum.incrementAndGet(), 160, 80);

        JPanel controls = new JPanel(new FlowLayout(FlowLayout.LEFT));
        JButton newBtn = new JButton("New Internal Frame");
        newBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                int n = frameNum.incrementAndGet();
                addInternalFrame(desktop, n, 24 + (n % 6) * 28, 24 + (n % 5) * 28);
            }
        });
        controls.add(newBtn);

        panel.add(controls, BorderLayout.NORTH);
        panel.add(desktop, BorderLayout.CENTER);
        return panel;
    }

    private static void addInternalFrame(JDesktopPane desktop, int index, int x, int y) {
        JInternalFrame iframe = new JInternalFrame("Document #" + index, true, true, true, true);
        iframe.setBounds(x, y, 260, 170);
        iframe.setLayout(new BorderLayout(6, 6));
        JLabel hdr = new JLabel("Internal Frame #" + index, SwingConstants.CENTER);
        hdr.setBorder(BorderFactory.createEmptyBorder(8, 8, 4, 8));
        iframe.add(hdr, BorderLayout.NORTH);
        iframe.add(
                new JScrollPane(new JTextArea("Editable content inside internal frame #" + index)),
                BorderLayout.CENTER);
        iframe.setVisible(true);
        desktop.add(iframe);
        try {
            iframe.setSelected(true);
        } catch (Exception ignored) {
            // Best effort selection
        }
    }

    private JPanel buildTableTab() {
        JPanel panel = new JPanel(new BorderLayout(8, 8));
        panel.setBorder(BorderFactory.createEmptyBorder(12, 12, 12, 12));

        String[] cols = {"Subsystem", "Implementation", "Java 8–25", "WASM"};
        Object[][] rows = {
                {"AWT Toolkit", "Unified DisplayBackend (X11 / Cocoa / Win32)", "Yes", "Yes"},
                {"Java2D Pipeline", "Pure-Rust Software Rasterizer", "Yes", "Yes"},
                {"Font Engine", "swash + FreeType / FontConfig", "Yes", "Yes"},
                {"Native Presentation", "winit + wgpu GPU Surface", "Yes", "N/A"},
                {"Browser Presentation", "WASI HostBridge + HTML5 Canvas", "Yes", "Yes"},
                {"Applets", "ristretto_appletviewer + LiveConnect", "Yes", "Yes"},
                {"Java Web Start", "ristretto_javaws + javax.jnlp.*", "Yes", "Yes"},
                {"Audio / MIDI", "cpal / midir / Web Audio Bridge", "Yes", "Yes"},
        };
        DefaultTableModel model = new DefaultTableModel(rows, cols);
        final JTable table = new JTable(model);
        table.setRowHeight(24);
        table.setAutoCreateRowSorter(true);
        table.getSelectionModel().addListSelectionListener(new ListSelectionListener() {
            @Override
            public void valueChanged(ListSelectionEvent e) {
                int r = table.getSelectedRow();
                if (!e.getValueIsAdjusting() && r >= 0) {
                    setStatus("Selected table row: " + table.getValueAt(r, 0));
                }
            }
        });

        panel.add(new JScrollPane(table), BorderLayout.CENTER);
        return panel;
    }

    private JPanel buildTreeAndJava2DTab() {
        DefaultMutableTreeNode root = new DefaultMutableTreeNode("Ristretto JVM");
        DefaultMutableTreeNode gui = new DefaultMutableTreeNode("GUI & Graphics");
        gui.add(new DefaultMutableTreeNode("java.awt"));
        gui.add(new DefaultMutableTreeNode("javax.swing"));
        gui.add(new DefaultMutableTreeNode("sun.java2d"));
        DefaultMutableTreeNode web = new DefaultMutableTreeNode("Applets & JNLP");
        web.add(new DefaultMutableTreeNode("java.applet.Applet"));
        web.add(new DefaultMutableTreeNode("javax.swing.JApplet"));
        web.add(new DefaultMutableTreeNode("netscape.javascript.JSObject"));
        web.add(new DefaultMutableTreeNode("javax.jnlp.ServiceManager"));
        root.add(gui);
        root.add(web);

        final JTree tree = new JTree(root);
        for (int i = 0; i < tree.getRowCount(); i++) {
            tree.expandRow(i);
        }
        tree.addTreeSelectionListener(new TreeSelectionListener() {
            @Override
            public void valueChanged(TreeSelectionEvent e) {
                if (e.getPath() != null) {
                    setStatus("Tree node: " + e.getPath().getLastPathComponent());
                }
            }
        });

        final Java2DCanvas canvas = new Java2DCanvas();
        this.animTimer = new Timer(45, new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                canvas.step();
            }
        });
        if (this.tabs != null && this.tabs.getSelectedIndex() == 3) {
            this.animTimer.start();
        }

        JSplitPane split = new JSplitPane(
                JSplitPane.HORIZONTAL_SPLIT, new JScrollPane(tree), canvas);
        split.setDividerLocation(240);
        split.setContinuousLayout(true);

        JPanel panel = new JPanel(new BorderLayout());
        panel.add(split, BorderLayout.CENTER);
        return panel;
    }

    private JPanel buildProgressAndSlidersTab() {
        JPanel panel = new JPanel(new GridBagLayout());
        panel.setBorder(BorderFactory.createEmptyBorder(20, 24, 20, 24));
        GridBagConstraints gbc = new GridBagConstraints();
        gbc.insets = new Insets(8, 8, 8, 8);
        gbc.fill = GridBagConstraints.HORIZONTAL;
        gbc.weightx = 1.0;

        final JProgressBar bar = new JProgressBar(0, 100);
        bar.setValue(65);
        bar.setStringPainted(true);

        final JSlider slider = new JSlider(0, 100, 65);
        slider.setMajorTickSpacing(25);
        slider.setMinorTickSpacing(5);
        slider.setPaintTicks(true);
        slider.setPaintLabels(true);
        slider.addChangeListener(new ChangeListener() {
            @Override
            public void stateChanged(ChangeEvent e) {
                bar.setValue(slider.getValue());
                setStatus("Slider value: " + slider.getValue() + "%");
            }
        });

        final JProgressBar indet = new JProgressBar();
        indet.setIndeterminate(true);
        indet.setStringPainted(true);
        indet.setString("Indeterminate Progress");

        gbc.gridx = 0;
        gbc.gridy = 0;
        panel.add(new JLabel("Synchronized Progress Bar:"), gbc);
        gbc.gridy = 1;
        panel.add(bar, gbc);
        gbc.gridy = 2;
        panel.add(new JLabel("Interactive Slider:"), gbc);
        gbc.gridy = 3;
        panel.add(slider, gbc);
        gbc.gridy = 4;
        panel.add(new JLabel("Indeterminate Bar:"), gbc);
        gbc.gridy = 5;
        panel.add(indet, gbc);

        return panel;
    }

    private JPanel buildListTab() {
        JPanel panel = new JPanel(new BorderLayout(8, 8));
        panel.setBorder(BorderFactory.createEmptyBorder(12, 12, 12, 12));

        final DefaultListModel<String> model = new DefaultListModel<String>();
        String[] items = {
                "Espresso", "Ristretto", "Macchiato", "Cortado",
                "Flat White", "Cappuccino", "Latte", "Americano"
        };
        for (String item : items) {
            model.addElement(item);
        }
        final JList<String> list = new JList<String>(model);
        list.setSelectionMode(ListSelectionModel.MULTIPLE_INTERVAL_SELECTION);
        list.setSelectedIndex(1);
        list.addListSelectionListener(new ListSelectionListener() {
            @Override
            public void valueChanged(ListSelectionEvent e) {
                if (!e.getValueIsAdjusting() && list.getSelectedValue() != null) {
                    setStatus("Selected list item: " + list.getSelectedValue());
                }
            }
        });

        JPanel controls = new JPanel(new FlowLayout(FlowLayout.LEFT));
        final JTextField addField = new JTextField("Affogato", 18);
        JButton addBtn = new JButton("Add Item");
        addBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                String txt = addField.getText().trim();
                if (!txt.isEmpty()) {
                    model.addElement(txt);
                    setStatus("Added: " + txt);
                }
            }
        });
        controls.add(addField);
        controls.add(addBtn);

        panel.add(new JScrollPane(list), BorderLayout.CENTER);
        panel.add(controls, BorderLayout.SOUTH);
        return panel;
    }

    private JPanel buildSplitPaneTab() {
        JTextArea left = new JTextArea(
                "Left Pane\n\nDrag the divider to resize panes smoothly.\n"
                        + "Nested JSplitPane combines horizontal and vertical dividers.");
        left.setLineWrap(true);
        left.setWrapStyleWord(true);

        JTextArea topRight = new JTextArea("Top-Right Pane\n\nSwing layout managers work identically across Java 8–25.");
        topRight.setLineWrap(true);
        topRight.setWrapStyleWord(true);

        JTextArea botRight = new JTextArea("Bottom-Right Pane\n\nRendered via pure-Rust Java2D framebuffer.");
        botRight.setLineWrap(true);
        botRight.setWrapStyleWord(true);

        JSplitPane rightSplit = new JSplitPane(
                JSplitPane.VERTICAL_SPLIT, new JScrollPane(topRight), new JScrollPane(botRight));
        rightSplit.setDividerLocation(220);
        rightSplit.setContinuousLayout(true);

        JSplitPane mainSplit = new JSplitPane(
                JSplitPane.HORIZONTAL_SPLIT, new JScrollPane(left), rightSplit);
        mainSplit.setDividerLocation(320);
        mainSplit.setContinuousLayout(true);

        JPanel panel = new JPanel(new BorderLayout());
        panel.add(mainSplit, BorderLayout.CENTER);
        return panel;
    }

    private JPanel buildHtmlAndTextTab() {
        JEditorPane htmlPane = new JEditorPane();
        htmlPane.setContentType("text/html");
        htmlPane.setEditable(false);
        htmlPane.setText(
                "<html><body style='font-family:SansSerif;padding:12px;'>"
                        + "<h2>Ristretto HTML &amp; Rich Text</h2>"
                        + "<p>Rendered with <b>javax.swing.JEditorPane</b> and <i>HTMLEditorKit</i>.</p>"
                        + "<ul><li>Pure-Rust JVM bytecode execution</li>"
                        + "<li>Full AWT, Swing, Java2D, Applets, and JNLP</li>"
                        + "<li>Desktop (winit/wgpu) and Browser (WASI + Canvas)</li></ul>"
                        + "</body></html>");

        JTextPane textPane = new JTextPane();
        StyledDocument doc = textPane.getStyledDocument();
        try {
            SimpleAttributeSet bold = new SimpleAttributeSet();
            StyleConstants.setBold(bold, true);
            StyleConstants.setFontSize(bold, 16);
            StyleConstants.setForeground(bold, new Color(0x1E, 0x40, 0xAF));
            doc.insertString(doc.getLength(), "Styled JTextPane Document\n\n", bold);

            SimpleAttributeSet body = new SimpleAttributeSet();
            StyleConstants.setFontSize(body, 13);
            doc.insertString(
                    doc.getLength(),
                    "Supports multiple styles, foreground colors, and live editing inside Ristretto.",
                    body);
        } catch (Exception ignored) {
            // Document insert cannot fail at end offset
        }

        JSplitPane split = new JSplitPane(
                JSplitPane.HORIZONTAL_SPLIT, new JScrollPane(htmlPane), new JScrollPane(textPane));
        split.setDividerLocation(460);

        JPanel panel = new JPanel(new BorderLayout());
        panel.add(split, BorderLayout.CENTER);
        return panel;
    }

    private JPanel buildComboBoxTab() {
        JPanel panel = new JPanel(new FlowLayout(FlowLayout.LEFT, 16, 16));
        String[] presets = {
                "Metal (Ocean)", "Nimbus", "Ristretto Classic", "High Contrast", "Java 25 LTS"
        };
        final JComboBox<String> combo = new JComboBox<String>(presets);
        final JLabel selectionLabel = new JLabel("Selected: " + presets[0]);
        combo.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                Object val = combo.getSelectedItem();
                selectionLabel.setText("Selected: " + val);
                setStatus("ComboBox selected: " + val);
            }
        });
        panel.add(new JLabel("Preset:"));
        panel.add(combo);
        panel.add(selectionLabel);
        return panel;
    }

    private JPanel buildOptionPanesTab(final Component rootOwner) {
        JPanel panel = new JPanel(new FlowLayout(FlowLayout.LEFT, 12, 16));
        final JLabel result = new JLabel("Dialog result: (none yet)");

        JButton infoBtn = new JButton("Show Info Dialog");
        infoBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                JOptionPane.showMessageDialog(
                        rootOwner, "Hello from Ristretto JOptionPane!", "Information",
                        JOptionPane.INFORMATION_MESSAGE);
                result.setText("Dialog result: Info acknowledged");
            }
        });

        JButton confirmBtn = new JButton("Show Confirm Dialog");
        confirmBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                int ans = JOptionPane.showConfirmDialog(
                        rootOwner, "Proceed with action?", "Confirm", JOptionPane.YES_NO_OPTION);
                result.setText("Dialog result: " + (ans == JOptionPane.YES_OPTION ? "YES" : "NO"));
            }
        });

        JButton inputBtn = new JButton("Show Input Dialog");
        inputBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                String text = JOptionPane.showInputDialog(rootOwner, "Enter your name:", "Ristretto");
                result.setText("Dialog result: " + text);
            }
        });

        panel.add(infoBtn);
        panel.add(confirmBtn);
        panel.add(inputBtn);
        panel.add(result);
        return panel;
    }

    private JPanel buildColorChooserTab() {
        JPanel panel = new JPanel(new BorderLayout(8, 8));
        final JColorChooser chooser = new JColorChooser(new Color(0x25, 0x63, 0xEB));
        final JLabel preview = new JLabel("Selected Color Preview", SwingConstants.CENTER);
        preview.setOpaque(true);
        preview.setBackground(chooser.getColor());
        preview.setForeground(Color.WHITE);
        preview.setPreferredSize(new Dimension(200, 40));
        chooser.getSelectionModel().addChangeListener(new ChangeListener() {
            @Override
            public void stateChanged(ChangeEvent e) {
                Color c = chooser.getColor();
                preview.setBackground(c);
                setStatus(String.format("Color: #%06X", c.getRGB() & 0xFFFFFF));
            }
        });
        panel.add(chooser, BorderLayout.CENTER);
        panel.add(preview, BorderLayout.SOUTH);
        return panel;
    }

    private JPanel buildFileChooserTab() {
        JPanel panel = new JPanel(new BorderLayout(8, 8));
        JFileChooser fc = new JFileChooser();
        fc.setControlButtonsAreShown(false);
        panel.add(fc, BorderLayout.CENTER);
        return panel;
    }

    private static void runOnEdt(Runnable task) {
        if (SwingUtilities.isEventDispatchThread()) {
            task.run();
        } else {
            try {
                SwingUtilities.invokeAndWait(task);
            } catch (Exception ignored) {
                task.run();
            }
        }
    }

    public void selectTab(final int index) {
        runOnEdt(new Runnable() {
            @Override
            public void run() {
                if (tabs != null && index >= 0 && index < tabs.getTabCount()) {
                    activateTab(index);
                    tabs.setSelectedIndex(index);
                }
            }
        });
    }

    public String getActiveTabTitle() {
        if (tabs == null || tabs.getSelectedIndex() < 0) {
            return "";
        }
        return tabs.getTitleAt(tabs.getSelectedIndex());
    }

    public int getTabCount() {
        return tabs != null ? tabs.getTabCount() : 0;
    }

    public void clickDemoButton() {
        runOnEdt(new Runnable() {
            @Override
            public void run() {
                if (primaryDemoButton != null) {
                    primaryDemoButton.doClick();
                }
            }
        });
    }

    public int getButtonClickCount() {
        return buttonClicks.get();
    }

    private static boolean isLookAndFeelSupported(String className) {
        if (className == null) {
            return false;
        }
        // Standard cross-platform L&Fs are always supported; probe platform-native L&Fs cleanly.
        if (className.startsWith("javax.swing.plaf.")
                || className.equals("com.sun.java.swing.plaf.motif.MotifLookAndFeel")) {
            return true;
        }
        try {
            Class<?> clazz = Class.forName(className);
            Object instance = clazz.getDeclaredConstructor().newInstance();
            return (instance instanceof javax.swing.LookAndFeel)
                    && ((javax.swing.LookAndFeel) instance).isSupportedLookAndFeel();
        } catch (Throwable ignored) {
            return false;
        }
    }

    public boolean switchLookAndFeel(final String className) {
        final boolean[] ok = {false};
        runOnEdt(new Runnable() {
            @Override
            public void run() {
                try {
                    UIManager.setLookAndFeel(className);
                    lafGeneration++;
                    if (activeTabIndex >= 0 && activeTabIndex < tabLafGeneration.length) {
                        tabLafGeneration[activeTabIndex] = lafGeneration;
                    }
                    Component root = frame != null ? frame : rootOwnerRef;
                    if (root != null) {
                        SwingUtilities.updateComponentTreeUI(root);
                        root.validate();
                        root.repaint();
                    }
                    setStatus("Switched Look & Feel to " + UIManager.getLookAndFeel().getName());
                    ok[0] = true;
                } catch (Exception ex) {
                    setStatus("L&F switch failed: " + ex.getMessage());
                }
            }
        });
        return ok[0];
    }

    public void setStatus(String text) {
        if (statusBar != null) {
            statusBar.setText(text);
        }
    }

    public void disposeFrame() {
        runOnEdt(new Runnable() {
            @Override
            public void run() {
                if (animTimer != null) {
                    animTimer.stop();
                }
                if (frame != null) {
                    frame.dispose();
                    frame = null;
                }
            }
        });
    }

    private static void playChime(final double freqHz, final int durationMs) {
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    float sampleRate = 22050f;
                    int frames = (int) (sampleRate * durationMs / 1000.0);
                    byte[] pcm = new byte[frames * 2];
                    for (int i = 0; i < frames; i++) {
                        double env = 1.0 - ((double) i / frames);
                        double v = Math.sin(2.0 * Math.PI * freqHz * i / sampleRate) * env * 0.35;
                        short s = (short) (v * 32767.0);
                        pcm[i * 2] = (byte) (s & 0xFF);
                        pcm[i * 2 + 1] = (byte) ((s >>> 8) & 0xFF);
                    }
                    AudioFormat fmt = new AudioFormat(sampleRate, 16, 1, true, false);
                    SourceDataLine line = AudioSystem.getSourceDataLine(fmt);
                    line.open(fmt);
                    line.start();
                    line.write(pcm, 0, pcm.length);
                    line.drain();
                    line.close();
                } catch (Exception ignored) {
                    // Audio hardware may be unavailable in headless/CI tests
                }
            }
        }, "SwingSet-Chime");
        t.setDaemon(true);
        t.start();
    }

    private static final class Java2DCanvas extends JPanel {
        private static final BasicStroke CURVE_STROKE = new BasicStroke(3f);
        private static final Color BG_TOP = new Color(0x0F, 0x17, 0x2A);
        private static final Color BG_BOTTOM = new Color(0x1E, 0x3A, 0x5F);
        private static final Color CURVE_COLOR = new Color(0x38, 0xBD, 0xF8);
        private static final Color BADGE_FILL = new Color(255, 255, 255, 45);
        private static final Font BADGE_FONT = new Font("SansSerif", Font.BOLD, 16);
        private static final RoundRectangle2D.Double BADGE_SHAPE =
                new RoundRectangle2D.Double(16, 16, 260, 44, 14, 14);

        private double phase;
        private java.awt.image.BufferedImage bgCache;
        private int bgWidth = -1;
        private int bgHeight = -1;
        private final CubicCurve2D.Double curve = new CubicCurve2D.Double();
        private final Ellipse2D.Double orb = new Ellipse2D.Double();

        Java2DCanvas() {
            setOpaque(true);
            setPreferredSize(new Dimension(480, 360));
            setBackground(BG_TOP);
        }

        void step() {
            phase += 0.08;
            repaint();
        }

        private void ensureBackgroundCache(int w, int h) {
            if (bgCache != null && bgWidth == w && bgHeight == h) {
                return;
            }
            bgWidth = w;
            bgHeight = h;
            bgCache = new java.awt.image.BufferedImage(
                    w, h, java.awt.image.BufferedImage.TYPE_INT_RGB);
            Graphics2D bgG = bgCache.createGraphics();
            try {
                bgG.setPaint(new GradientPaint(0, 0, BG_TOP, w, h, BG_BOTTOM));
                bgG.fillRect(0, 0, w, h);
            } finally {
                bgG.dispose();
            }
        }

        @Override
        protected void paintComponent(Graphics g) {
            int w = getWidth();
            int h = getHeight();
            if (w <= 0 || h <= 0) {
                return;
            }
            Graphics2D g2 = (Graphics2D) g.create();
            try {
                ensureBackgroundCache(w, h);
                g2.drawImage(bgCache, 0, 0, null);

                g2.setRenderingHint(
                        RenderingHints.KEY_ANTIALIASING, RenderingHints.VALUE_ANTIALIAS_ON);

                g2.setStroke(CURVE_STROKE);
                g2.setColor(CURVE_COLOR);
                double cy = h * 0.5;
                curve.setCurve(
                        24, cy,
                        w * 0.33, cy + Math.sin(phase) * 90,
                        w * 0.66, cy + Math.cos(phase) * 90,
                        w - 24, cy);
                g2.draw(curve);

                double rx = Math.min(w, h) * 0.28;
                double ry = Math.min(w, h) * 0.24;
                double cx = w * 0.5;
                for (int i = 0; i < 6; i++) {
                    double a = phase + i * (Math.PI / 3.0);
                    double ox = cx + Math.cos(a) * rx;
                    double oy = cy + Math.sin(a) * ry;
                    g2.setColor(Color.getHSBColor(
                            (float) ((i / 6.0) + phase * 0.02) % 1f, 0.75f, 0.95f));
                    orb.setFrame(ox - 16, oy - 16, 32, 32);
                    g2.fill(orb);
                }

                g2.setColor(BADGE_FILL);
                g2.fill(BADGE_SHAPE);
                g2.setColor(Color.WHITE);
                g2.setFont(BADGE_FONT);
                g2.drawString("Ristretto Java2D Showcase", 30, 44);
            } finally {
                g2.dispose();
            }
        }
    }
}
