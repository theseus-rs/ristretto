package org.ristretto.swingset;

import java.awt.BorderLayout;
import javax.swing.JApplet;
import javax.swing.SwingUtilities;

/**
 * {@link JApplet} entry point for launching Ristretto SwingSet inside {@code appletviewer} or
 * {@code <applet-desc>} JNLP mode.
 */
public final class RistrettoSwingSetApplet extends JApplet {
    private RistrettoSwingSet app;

    @Override
    public void init() {
        try {
            SwingUtilities.invokeAndWait(new Runnable() {
                @Override
                public void run() {
                    app = new RistrettoSwingSet();
                    setJMenuBar(app.createMenuBar(RistrettoSwingSetApplet.this));
                    getContentPane().setLayout(new BorderLayout());
                    getContentPane().add(
                            app.createRootPanel(RistrettoSwingSetApplet.this), BorderLayout.CENTER);
                    String tabParam = getParameter("tab");
                    if (tabParam != null) {
                        try {
                            app.selectTab(Integer.parseInt(tabParam.trim()));
                        } catch (NumberFormatException ignored) {
                            // Keep default tab
                        }
                    }
                }
            });
        } catch (Exception ex) {
            throw new RuntimeException("Failed to initialize RistrettoSwingSetApplet", ex);
        }
    }

    @Override
    public String getAppletInfo() {
        return "Ristretto SwingSet Applet — Clean-room Swing Showcase (Apache-2.0 / MIT)";
    }

    @Override
    public String[][] getParameterInfo() {
        return new String[][] {
                {"title", "String", "Optional display title"},
                {"tab", "int", "Initial selected tab index (0-11)"},
        };
    }

    @Override
    public void destroy() {
        if (app != null) {
            app.disposeFrame();
        }
    }
}
