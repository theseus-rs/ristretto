import java.awt.Color;
import java.awt.Graphics2D;
import java.awt.color.ColorSpace;
import java.awt.color.ICC_Profile;
import java.awt.image.BufferedImage;
import java.awt.image.ColorConvertOp;

public class Test {
    private static void assertFloatNear(String label, float actual, float expected, float tol) {
        if (Float.isNaN(actual) || Math.abs(actual - expected) > tol) {
            throw new AssertionError(label + ": expected " + expected + " +/- " + tol + ", got " + actual);
        }
    }

    public static void main(String[] args) {
        // 1. Built-in ICC_Profile loading, raw data roundtrip, and tag editing on a copy
        int[] spaces = {
            ColorSpace.CS_sRGB,
            ColorSpace.CS_LINEAR_RGB,
            ColorSpace.CS_GRAY,
            ColorSpace.CS_CIEXYZ,
            ColorSpace.CS_PYCC
        };
        for (int csId : spaces) {
            ICC_Profile prof = ICC_Profile.getInstance(csId);
            byte[] data = prof.getData();
            if (data == null || data.length < 128) {
                throw new AssertionError("invalid ICC profile data for " + csId);
            }
            byte[] head = prof.getData(ICC_Profile.icSigHead);
            if (head == null || head.length != 128) {
                throw new AssertionError("invalid icSigHead for " + csId);
            }
        }

        byte[] srgbCopyBytes = ICC_Profile.getInstance(ColorSpace.CS_sRGB).getData();
        ICC_Profile copy = ICC_Profile.getInstance(srgbCopyBytes);
        byte[] customTag = new byte[]{'t', 'e', 'x', 't', 0, 0, 0, 0, 'O', 'K', 0, 0};
        copy.setData(ICC_Profile.icSigCopyrightTag, customTag);
        byte[] readBack = copy.getData(ICC_Profile.icSigCopyrightTag);
        if (readBack == null || readBack.length != customTag.length || readBack[8] != 'O' || readBack[9] != 'K') {
            throw new AssertionError("ICC_Profile setData/getData roundtrip mismatch");
        }

        // 2. ColorSpace sRGB <-> CIEXYZ and LINEAR_RGB <-> sRGB conversions
        ColorSpace srgb = ColorSpace.getInstance(ColorSpace.CS_sRGB);
        float[] whiteXyz = srgb.toCIEXYZ(new float[]{1.0f, 1.0f, 1.0f});
        // D50 white in ICC XYZ: ~(0.9642, 1.0, 0.8249)
        assertFloatNear("white-X", whiteXyz[0], 0.9642f, 0.03f);
        assertFloatNear("white-Y", whiteXyz[1], 1.0000f, 0.03f);
        assertFloatNear("white-Z", whiteXyz[2], 0.8249f, 0.03f);

        float[] rgbBack = srgb.fromCIEXYZ(whiteXyz);
        assertFloatNear("white-R", rgbBack[0], 1.0f, 0.03f);
        assertFloatNear("white-G", rgbBack[1], 1.0f, 0.03f);
        assertFloatNear("white-B", rgbBack[2], 1.0f, 0.03f);

        ColorSpace gray = ColorSpace.getInstance(ColorSpace.CS_GRAY);
        float[] midGrayRgb = gray.toRGB(new float[]{0.5f});
        assertFloatNear("gray-R==G", midGrayRgb[0], midGrayRgb[1], 0.03f);
        assertFloatNear("gray-G==B", midGrayRgb[1], midGrayRgb[2], 0.03f);
        float[] grayBack = gray.fromRGB(midGrayRgb);
        assertFloatNear("gray-roundtrip", grayBack[0], 0.5f, 0.05f);

        // 3. ColorConvertOp: sRGB BufferedImage -> GRAY and in-place filter(img, img)
        BufferedImage rgbImg = new BufferedImage(8, 8, BufferedImage.TYPE_INT_RGB);
        Graphics2D g = rgbImg.createGraphics();
        g.setColor(new Color(200, 200, 200));
        g.fillRect(0, 0, 8, 8);
        g.dispose();

        ColorConvertOp toGray = new ColorConvertOp(gray, null);
        BufferedImage grayImg = toGray.filter(rgbImg, null);
        int gPx = grayImg.getRGB(4, 4);
        int gr = (gPx >>> 16) & 0xFF;
        int gg = (gPx >>> 8) & 0xFF;
        int gb = gPx & 0xFF;
        if (Math.abs(gr - 200) > 15 || gr != gg || gg != gb) {
            throw new AssertionError("unexpected gray conversion pixel: 0x" + Integer.toHexString(gPx));
        }

        ColorConvertOp identity = new ColorConvertOp(srgb, srgb, null);
        identity.filter(rgbImg, rgbImg);
        int afterInPlace = rgbImg.getRGB(4, 4);
        if (Math.abs(((afterInPlace >>> 16) & 0xFF) - 200) > 4) {
            throw new AssertionError("in-place ColorConvertOp corrupted pixel: 0x" + Integer.toHexString(afterInPlace));
        }

        System.out.println("JAVA2D_COLOR_MANAGEMENT_OK");
    }
}
