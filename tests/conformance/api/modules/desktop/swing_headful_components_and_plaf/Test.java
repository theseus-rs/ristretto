import java.awt.BorderLayout;
import java.awt.image.BufferedImage;
import javax.swing.JButton;
import javax.swing.JComboBox;
import javax.swing.JFrame;
import javax.swing.JPanel;
import javax.swing.JTable;
import javax.swing.JTextField;
import javax.swing.SwingUtilities;
import javax.swing.UIManager;

public class Test {
    public static void main(String[] args) throws Exception {
        final String[] result = new String[1];
        SwingUtilities.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                JFrame frame = new JFrame("swing-conformance");
                JPanel panel = new JPanel(new BorderLayout());
                JButton btn = new JButton("Press");
                JTextField tf = new JTextField("value", 12);
                JComboBox<String> combo = new JComboBox<String>(new String[] { "one", "two" });
                JTable table = new JTable(new Object[][] { { "a", "1" } }, new Object[] { "K", "V" });
                panel.add(btn, BorderLayout.NORTH);
                panel.add(tf, BorderLayout.CENTER);
                panel.add(combo, BorderLayout.WEST);
                panel.add(table, BorderLayout.SOUTH);
                frame.setContentPane(panel);
                frame.pack();
                frame.setVisible(true);

                BufferedImage img = new BufferedImage(
                        Math.max(1, panel.getWidth()), Math.max(1, panel.getHeight()), BufferedImage.TYPE_INT_ARGB);
                panel.paint(img.getGraphics());
                result[0] = "LAF:" + (UIManager.getLookAndFeel() != null)
                        + "|PACK_GT_0:" + (frame.getWidth() > 0 && frame.getHeight() > 0)
                        + "|TF:" + tf.getText()
                        + "|COMBO:" + combo.getSelectedItem();
                frame.dispose();
            }
        });
        System.out.println(result[0]);
    }
}
