import java.awt.Font;
import java.awt.GraphicsEnvironment;
import java.util.Locale;

public class Test {
    public static void main(String[] args) {
        if (System.getProperty("java.awt.headless") != null) {
            throw new AssertionError(
                "expected java.awt.headless to be unset, got " + System.getProperty("java.awt.headless")
            );
        }
        if (!GraphicsEnvironment.isHeadless()) {
            throw new AssertionError("expected default headless mode on macOS");
        }

        GraphicsEnvironment ge = GraphicsEnvironment.getLocalGraphicsEnvironment();
        if (ge == null) {
            throw new AssertionError("expected non-null GraphicsEnvironment");
        }

        // Exercise the exact bold logical font initialization pattern used by Jenkins ChartUtil.
        Font chartFont = new Font(Font.SANS_SERIF, Font.BOLD, 18);
        String chartText = chartFont.toString();
        if (!chartText.contains("family=" + Font.SANS_SERIF)
            || !chartText.contains("name=" + Font.SANS_SERIF)
            || !chartText.contains("style=bold")
            || !chartText.contains("size=18")) {
            throw new AssertionError("unexpected chart font string: " + chartText);
        }

        String[] logicalNames = {
            Font.SANS_SERIF,
            Font.SERIF,
            Font.MONOSPACED,
            Font.DIALOG,
            Font.DIALOG_INPUT
        };
        int[] styles = {
            Font.PLAIN,
            Font.BOLD,
            Font.ITALIC,
            Font.BOLD | Font.ITALIC
        };

        for (String name : logicalNames) {
            for (int style : styles) {
                Font font = new Font(name, style, 14);
                String family = font.getFamily(Locale.ROOT);
                if (!name.equals(family)) {
                    throw new AssertionError("expected family " + name + ", got " + family);
                }
                if (font.getStyle() != style || font.getSize() != 14) {
                    throw new AssertionError("unexpected style/size for " + font);
                }
            }
        }
    }
}
