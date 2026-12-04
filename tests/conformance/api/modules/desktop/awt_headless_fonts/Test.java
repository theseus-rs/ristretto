import java.awt.Font;
import java.awt.GraphicsEnvironment;
import java.util.Locale;

public class Test {
    public static void main(String[] args) {
        if (!GraphicsEnvironment.isHeadless()) {
            throw new AssertionError("expected headless mode");
        }

        String[] logicalNames = {
            Font.SANS_SERIF,
            Font.SERIF,
            Font.MONOSPACED,
            Font.DIALOG,
            Font.DIALOG_INPUT
        };

        for (String name : logicalNames) {
            Font plain = new Font(name, Font.PLAIN, 12);
            String family = plain.getFamily(Locale.ROOT);
            if (family == null || family.isEmpty()) {
                throw new AssertionError("empty family for " + name);
            }
            if (!name.equals(plain.getName())) {
                throw new AssertionError("unexpected name: " + plain.getName());
            }
            if (!name.equals(family)) {
                throw new AssertionError("expected family " + name + ", got " + family);
            }
            if (plain.getStyle() != Font.PLAIN || plain.getSize() != 12) {
                throw new AssertionError("unexpected style/size for " + plain);
            }
            String text = plain.toString();
            if (!text.contains("family=" + name) || !text.contains("name=" + name)) {
                throw new AssertionError("unexpected toString: " + text);
            }

            Font bold = plain.deriveFont(Font.BOLD, 16.0f);
            if (!bold.isBold() || bold.isItalic() || bold.getSize() != 16) {
                throw new AssertionError("unexpected derived bold font: " + bold);
            }
            if (!name.equals(bold.getFamily(Locale.ROOT))) {
                throw new AssertionError("derived bold family mismatch: " + bold.getFamily(Locale.ROOT));
            }

            Font italic = plain.deriveFont(Font.ITALIC);
            if (!italic.isItalic() || italic.isBold()) {
                throw new AssertionError("unexpected derived italic font: " + italic);
            }
            System.out.println(name + ":" + family + ":" + bold.getStyle() + ":" + bold.getSize());
        }
    }
}
