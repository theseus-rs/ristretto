import java.awt.Color;
import java.awt.Font;
import java.awt.FontMetrics;
import java.awt.Graphics2D;
import java.awt.GraphicsEnvironment;
import java.awt.RenderingHints;
import java.awt.Shape;
import java.awt.font.FontRenderContext;
import java.awt.font.GlyphVector;
import java.awt.font.TextLayout;
import java.awt.geom.Rectangle2D;
import java.awt.image.BufferedImage;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.TreeMap;

public class Test {
    private static byte[] buildGlyphRect(int xMin, int yMin, int xMax, int yMax) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        DataOutputStream d = new DataOutputStream(out);
        d.writeShort(1); // numberOfContours
        d.writeShort(xMin);
        d.writeShort(yMin);
        d.writeShort(xMax);
        d.writeShort(yMax);
        d.writeShort(3); // endPtsOfContours[0]
        d.writeShort(0); // instructionLength
        // 4 on-curve flags (bit 0 = 1)
        d.writeByte(1);
        d.writeByte(1);
        d.writeByte(1);
        d.writeByte(1);
        // x deltas (clockwise: bottom-left -> top-left -> top-right -> bottom-right)
        d.writeShort(xMin);
        d.writeShort(0);
        d.writeShort(xMax - xMin);
        d.writeShort(0);
        // y deltas
        d.writeShort(yMin);
        d.writeShort(yMax - yMin);
        d.writeShort(0);
        d.writeShort(-(yMax - yMin));
        while ((out.size() & 3) != 0) {
            out.write(0);
        }
        return out.toByteArray();
    }

    private static int tableChecksum(byte[] data) {
        long sum = 0;
        int len = data.length;
        for (int i = 0; i < len; i += 4) {
            long word = 0;
            for (int j = 0; j < 4; j++) {
                word <<= 8;
                if (i + j < len) {
                    word |= (data[i + j] & 0xFFL);
                }
            }
            sum = (sum + word) & 0xFFFFFFFFL;
        }
        return (int) sum;
    }

    private static byte[] buildMinimalTrueTypeFont() throws IOException {
        // Glyphs: 0=.notdef, 1=' ' (empty), 2='A', 3='B', 4='C'
        byte[] g0 = buildGlyphRect(100, 0, 500, 700);
        byte[] g1 = new byte[0];
        byte[] g2 = buildGlyphRect(50, 0, 550, 700);
        byte[] g3 = buildGlyphRect(50, 0, 550, 600);
        byte[] g4 = buildGlyphRect(50, 0, 550, 500);
        byte[][] glyphs = {g0, g1, g2, g3, g4};

        ByteArrayOutputStream glyfOut = new ByteArrayOutputStream();
        int[] offsets = new int[glyphs.length + 1];
        for (int i = 0; i < glyphs.length; i++) {
            offsets[i] = glyfOut.size();
            glyfOut.write(glyphs[i]);
        }
        offsets[glyphs.length] = glyfOut.size();

        ByteArrayOutputStream locaOut = new ByteArrayOutputStream();
        DataOutputStream loca = new DataOutputStream(locaOut);
        for (int off : offsets) {
            loca.writeInt(off);
        }

        // head (54 bytes)
        ByteArrayOutputStream headOut = new ByteArrayOutputStream();
        DataOutputStream head = new DataOutputStream(headOut);
        head.writeInt(0x00010000); // version
        head.writeInt(0x00010000); // fontRevision
        head.writeInt(0);          // checkSumAdjustment (patched later)
        head.writeInt(0x5F0F3CF5); // magicNumber
        head.writeShort(0x000B);   // flags
        head.writeShort(1000);     // unitsPerEm
        head.writeLong(0);         // created
        head.writeLong(0);         // modified
        head.writeShort(0);        // xMin
        head.writeShort(-200);     // yMin
        head.writeShort(600);      // xMax
        head.writeShort(800);      // yMax
        head.writeShort(0);        // macStyle
        head.writeShort(8);        // lowestRecPPEM
        head.writeShort(2);        // fontDirectionHint
        head.writeShort(1);        // indexToLocFormat (32-bit offsets)
        head.writeShort(0);        // glyphDataFormat

        // hhea (36 bytes)
        ByteArrayOutputStream hheaOut = new ByteArrayOutputStream();
        DataOutputStream hhea = new DataOutputStream(hheaOut);
        hhea.writeInt(0x00010000);
        hhea.writeShort(800);   // ascent
        hhea.writeShort(-200);  // descent
        hhea.writeShort(0);     // lineGap
        hhea.writeShort(600);   // advanceWidthMax
        hhea.writeShort(0);     // minLeftSideBearing
        hhea.writeShort(0);     // minRightSideBearing
        hhea.writeShort(550);   // xMaxExtent
        hhea.writeShort(1);     // caretSlopeRise
        hhea.writeShort(0);     // caretSlopeRun
        hhea.writeShort(0);     // caretOffset
        hhea.writeLong(0);      // reserved
        hhea.writeShort(0);     // metricDataFormat
        hhea.writeShort(5);     // numberOfHMetrics

        // hmtx (5 entries)
        ByteArrayOutputStream hmtxOut = new ByteArrayOutputStream();
        DataOutputStream hmtx = new DataOutputStream(hmtxOut);
        int[] advs = {600, 400, 600, 600, 600};
        int[] lsbs = {100, 0, 50, 50, 50};
        for (int i = 0; i < 5; i++) {
            hmtx.writeShort(advs[i]);
            hmtx.writeShort(lsbs[i]);
        }

        // maxp (32 bytes, version 1.0)
        ByteArrayOutputStream maxpOut = new ByteArrayOutputStream();
        DataOutputStream maxp = new DataOutputStream(maxpOut);
        maxp.writeInt(0x00010000);
        maxp.writeShort(5); // numGlyphs
        maxp.writeShort(4); // maxPoints
        maxp.writeShort(1); // maxContours
        for (int i = 0; i < 11; i++) {
            maxp.writeShort(0);
        }

        // OS/2 (version 3, 96 bytes)
        ByteArrayOutputStream os2Out = new ByteArrayOutputStream();
        DataOutputStream os2 = new DataOutputStream(os2Out);
        os2.writeShort(3);    // version
        os2.writeShort(600);  // xAvgCharWidth
        os2.writeShort(400);  // usWeightClass
        os2.writeShort(5);    // usWidthClass
        os2.writeShort(0);    // fsType
        for (int i = 0; i < 11; i++) {
            os2.writeShort(0);
        }
        os2.write(new byte[10]); // panose
        os2.writeInt(1);         // ulUnicodeRange1 (Basic Latin)
        os2.writeInt(0);
        os2.writeInt(0);
        os2.writeInt(0);
        os2.write("RIST".getBytes(StandardCharsets.US_ASCII));
        os2.writeShort(0x0040); // fsSelection REGULAR
        os2.writeShort(0x0020); // usFirstCharIndex
        os2.writeShort(0x0043); // usLastCharIndex
        os2.writeShort(800);    // sTypoAscender
        os2.writeShort(-200);   // sTypoDescender
        os2.writeShort(0);      // sTypoLineGap
        os2.writeShort(800);    // usWinAscent
        os2.writeShort(200);    // usWinDescent
        os2.writeInt(1);        // ulCodePageRange1
        os2.writeInt(0);        // ulCodePageRange2
        os2.writeShort(500);    // sxHeight
        os2.writeShort(700);    // sCapHeight
        os2.writeShort(0);      // usDefaultChar
        os2.writeShort(0x0020); // usBreakChar
        os2.writeShort(1);      // usMaxContext

        // post (version 3.0, 32 bytes)
        ByteArrayOutputStream postOut = new ByteArrayOutputStream();
        DataOutputStream post = new DataOutputStream(postOut);
        post.writeInt(0x00030000);
        post.writeInt(0);
        post.writeShort(-100);
        post.writeShort(50);
        post.writeInt(0);
        post.writeInt(0);
        post.writeInt(0);
        post.writeInt(0);
        post.writeInt(0);

        // cmap (format 4: segments [0x20..0x20]->1, [0x41..0x43]->2..4, [0xFFFF..0xFFFF]->0)
        ByteArrayOutputStream subOut = new ByteArrayOutputStream();
        DataOutputStream sub = new DataOutputStream(subOut);
        int segCount = 3;
        sub.writeShort(4);              // format
        sub.writeShort(14 + segCount * 8 + 2); // length
        sub.writeShort(0);              // language
        sub.writeShort(segCount * 2);   // segCountX2
        sub.writeShort(4);              // searchRange
        sub.writeShort(1);              // entrySelector
        sub.writeShort(2);              // rangeShift
        // endCode
        sub.writeShort(0x0020);
        sub.writeShort(0x0043);
        sub.writeShort(0xFFFF);
        sub.writeShort(0); // reservedPad
        // startCode
        sub.writeShort(0x0020);
        sub.writeShort(0x0041);
        sub.writeShort(0xFFFF);
        // idDelta
        sub.writeShort(1 - 0x0020);
        sub.writeShort(2 - 0x0041);
        sub.writeShort(1);
        // idRangeOffset
        sub.writeShort(0);
        sub.writeShort(0);
        sub.writeShort(0);
        byte[] subBytes = subOut.toByteArray();

        ByteArrayOutputStream cmapOut = new ByteArrayOutputStream();
        DataOutputStream cmap = new DataOutputStream(cmapOut);
        cmap.writeShort(0); // version
        cmap.writeShort(2); // numTables
        // platform 0 encoding 3
        cmap.writeShort(0);
        cmap.writeShort(3);
        cmap.writeInt(20);
        // platform 3 encoding 1
        cmap.writeShort(3);
        cmap.writeShort(1);
        cmap.writeInt(20);
        cmap.write(subBytes);

        // name table (platform 3 encoding 1 lang 0x0409)
        int[] nameIds = {1, 2, 4, 6};
        String[] nameStrs = {"RistrettoTestFont", "Regular", "RistrettoTestFont", "RistrettoTestFont"};
        ByteArrayOutputStream strStorage = new ByteArrayOutputStream();
        int[] strOffs = new int[nameIds.length];
        int[] strLens = new int[nameIds.length];
        for (int i = 0; i < nameIds.length; i++) {
            strOffs[i] = strStorage.size();
            byte[] utf16 = nameStrs[i].getBytes(StandardCharsets.UTF_16BE);
            strLens[i] = utf16.length;
            strStorage.write(utf16);
        }
        ByteArrayOutputStream nameOut = new ByteArrayOutputStream();
        DataOutputStream name = new DataOutputStream(nameOut);
        name.writeShort(0);
        name.writeShort(nameIds.length);
        name.writeShort(6 + nameIds.length * 12);
        for (int i = 0; i < nameIds.length; i++) {
            name.writeShort(3);
            name.writeShort(1);
            name.writeShort(0x0409);
            name.writeShort(nameIds[i]);
            name.writeShort(strLens[i]);
            name.writeShort(strOffs[i]);
        }
        name.write(strStorage.toByteArray());

        TreeMap<String, byte[]> tables = new TreeMap<>();
        tables.put("OS/2", os2Out.toByteArray());
        tables.put("cmap", cmapOut.toByteArray());
        tables.put("glyf", glyfOut.toByteArray());
        tables.put("head", headOut.toByteArray());
        tables.put("hhea", hheaOut.toByteArray());
        tables.put("hmtx", hmtxOut.toByteArray());
        tables.put("loca", locaOut.toByteArray());
        tables.put("maxp", maxpOut.toByteArray());
        tables.put("name", nameOut.toByteArray());
        tables.put("post", postOut.toByteArray());

        int numTables = tables.size();
        int entrySelector = 31 - Integer.numberOfLeadingZeros(numTables);
        int searchRange = (1 << entrySelector) * 16;
        int rangeShift = numTables * 16 - searchRange;

        ByteArrayOutputStream fontOut = new ByteArrayOutputStream();
        DataOutputStream f = new DataOutputStream(fontOut);
        f.writeInt(0x00010000);
        f.writeShort(numTables);
        f.writeShort(searchRange);
        f.writeShort(entrySelector);
        f.writeShort(rangeShift);

        int curOffset = 12 + numTables * 16;
        int headFileOffset = 0;
        for (Map.Entry<String, byte[]> e : tables.entrySet()) {
            byte[] td = e.getValue();
            if ("head".equals(e.getKey())) {
                headFileOffset = curOffset;
            }
            f.write(e.getKey().getBytes(StandardCharsets.US_ASCII));
            f.writeInt(tableChecksum(td));
            f.writeInt(curOffset);
            f.writeInt(td.length);
            curOffset += (td.length + 3) & ~3;
        }
        for (byte[] td : tables.values()) {
            f.write(td);
            int pad = (4 - (td.length & 3)) & 3;
            for (int p = 0; p < pad; p++) {
                f.writeByte(0);
            }
        }
        byte[] result = fontOut.toByteArray();
        int fullSum = tableChecksum(result);
        int adj = (int) ((0xB1B0AFBAL - (fullSum & 0xFFFFFFFFL)) & 0xFFFFFFFFL);
        int adjOff = headFileOffset + 8;
        result[adjOff] = (byte) (adj >>> 24);
        result[adjOff + 1] = (byte) (adj >>> 16);
        result[adjOff + 2] = (byte) (adj >>> 8);
        result[adjOff + 3] = (byte) adj;
        return result;
    }

    private static int countNonWhitePixels(BufferedImage img) {
        int count = 0;
        for (int y = 0; y < img.getHeight(); y++) {
            for (int x = 0; x < img.getWidth(); x++) {
                if ((img.getRGB(x, y) & 0x00FFFFFF) != 0x00FFFFFF) {
                    count++;
                }
            }
        }
        return count;
    }

    public static void main(String[] args) throws Exception {
        // 1. OS font discovery returns at least one available family
        String[] families = GraphicsEnvironment.getLocalGraphicsEnvironment().getAvailableFontFamilyNames();
        if (families == null || families.length == 0) {
            throw new AssertionError("expected available font families");
        }

        // 2. Load deterministic in-memory TrueType font via Font.createFont
        byte[] ttfBytes = buildMinimalTrueTypeFont();
        Font base = Font.createFont(Font.TRUETYPE_FONT, new ByteArrayInputStream(ttfBytes));
        if (!"RistrettoTestFont".equals(base.getFamily())) {
            throw new AssertionError("unexpected font family: " + base.getFamily());
        }
        if (base.getNumGlyphs() != 5) {
            throw new AssertionError("expected 5 glyphs, got " + base.getNumGlyphs());
        }
        if (!base.canDisplay('A') || !base.canDisplay('B') || !base.canDisplay('C')) {
            throw new AssertionError("font should display A, B, C");
        }

        Font font = base.deriveFont(20.0f);

        // 3. FontMetrics verification (ascent=16, descent=4, advance('A')=12 at 20pt/1000upem)
        BufferedImage canvas = new BufferedImage(80, 40, BufferedImage.TYPE_INT_RGB);
        Graphics2D g = canvas.createGraphics();
        g.setFont(font);
        FontMetrics fm = g.getFontMetrics();
        if (fm.getAscent() < 14 || fm.getAscent() > 18) {
            throw new AssertionError("unexpected ascent: " + fm.getAscent());
        }
        if (fm.getDescent() < 2 || fm.getDescent() > 6) {
            throw new AssertionError("unexpected descent: " + fm.getDescent());
        }
        int advA = fm.charWidth('A');
        int advABC = fm.stringWidth("ABC");
        if (advA != 12 || advABC != 36) {
            throw new AssertionError("unexpected advances: A=" + advA + " ABC=" + advABC);
        }

        // 4. GlyphVector, SunLayoutEngine shaping (layoutGlyphVector), and vector outlines
        FontRenderContext frc = new FontRenderContext(null, true, true);
        GlyphVector gv = font.layoutGlyphVector(frc, "A BC".toCharArray(), 0, 4, Font.LAYOUT_LEFT_TO_RIGHT);
        if (gv.getNumGlyphs() != 4) {
            throw new AssertionError("expected 4 glyphs, got " + gv.getNumGlyphs());
        }
        Shape outline = gv.getOutline(0.0f, 0.0f);
        Rectangle2D outlineBounds = outline.getBounds2D();
        if (outlineBounds.getWidth() < 30.0 || outlineBounds.getHeight() < 10.0) {
            throw new AssertionError("unexpected outline bounds: " + outlineBounds);
        }

        // 5. TextLayout metrics & outline
        TextLayout layout = new TextLayout("ABC", font, frc);
        if (Math.abs(layout.getAdvance() - 36.0f) > 1.0f) {
            throw new AssertionError("unexpected TextLayout advance: " + layout.getAdvance());
        }
        if (layout.getBounds().getWidth() < 25.0) {
            throw new AssertionError("unexpected TextLayout bounds: " + layout.getBounds());
        }

        // 6. drawString rasterization in aliased (OFF), grayscale AA (ON), and LCD (HRGB) modes
        Object[] hints = {
            RenderingHints.VALUE_TEXT_ANTIALIAS_OFF,
            RenderingHints.VALUE_TEXT_ANTIALIAS_ON,
            RenderingHints.VALUE_TEXT_ANTIALIAS_LCD_HRGB
        };
        for (Object hint : hints) {
            g.setColor(Color.WHITE);
            g.fillRect(0, 0, 80, 40);
            g.setRenderingHint(RenderingHints.KEY_TEXT_ANTIALIASING, hint);
            g.setColor(Color.BLACK);
            g.drawString("ABC", 4, 24);
            int ink = countNonWhitePixels(canvas);
            if (ink < 150) {
                throw new AssertionError("too few ink pixels (" + ink + ") for hint " + hint);
            }
            // Margin should remain untouched white
            if ((canvas.getRGB(75, 35) & 0x00FFFFFF) != 0x00FFFFFF) {
                throw new AssertionError("margin pixel overwritten for hint " + hint);
            }
        }
        g.dispose();

        System.out.println("JAVA2D_FONTS_SHAPING_AND_TEXT_OK");
    }
}
