import java.awt.color.ColorSpace;
import java.awt.color.ICC_ColorSpace;
import java.awt.color.ICC_Profile;
import java.awt.image.ColorConvertOp;
import java.awt.image.DataBuffer;
import java.awt.image.Raster;
import java.awt.image.WritableRaster;
import java.nio.ByteBuffer;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        ICC_Profile gray = ICC_Profile.getInstance(ColorSpace.CS_GRAY);
        ICC_Profile linear = ICC_Profile.getInstance(ColorSpace.CS_LINEAR_RGB);
        ICC_Profile srgb = ICC_Profile.getInstance(ColorSpace.CS_sRGB);
        int[] samples = {0, 8192, 32768, 49152, 65535};
        WritableRaster src = Raster.createInterleavedRaster(DataBuffer.TYPE_USHORT, samples.length, 1, 1, null);
        for (int x = 0; x < samples.length; x++) {
            src.setSample(x, 0, 0, samples[x]);
        }
        ColorConvertOp op = new ColorConvertOp(new ICC_Profile[] {gray, linear, srgb}, null);
        for (int type : new int[] {DataBuffer.TYPE_BYTE, DataBuffer.TYPE_USHORT}) {
            WritableRaster dst = Raster.createInterleavedRaster(type, samples.length, 1, 3, null);
            Checks.assertTrue(op.filter(src, dst) == dst, "destination raster reused");
            double maximum = type == DataBuffer.TYPE_BYTE ? 255.0 : 65535.0;
            for (int x = 0; x < samples.length; x++) {
                // sRGB encodes a linear gray value with the standard piecewise transfer function.
                double luminance = samples[x] / 65535.0;
                double expected = luminance <= 0.0031308 ? 12.92 * luminance
                        : 1.055 * Math.pow(luminance, 1.0 / 2.4) - 0.055;
                for (int band = 0; band < 3; band++) {
                    double actual = dst.getSample(x, 0, band) / maximum;
                    Checks.assertTrue(Math.abs(expected - actual) < 0.012, "converted gray sample " + x + "/" + band);
                }
            }
        }
        checkAbstractProfileChain(srgb, linear);
        for (boolean wide : new boolean[]{false, true}) checkLookupTables(wide);
        System.out.println("ICC gray raster chain passed");
    }

    private static void checkAbstractProfileChain(ICC_Profile srgb, ICC_Profile linear) {
        ICC_Profile xyz = ICC_Profile.getInstance(ColorSpace.CS_CIEXYZ);
        int[][] pixels = {{64, 160, 240}, {235, 111, 86}, {180, 175, 170}};
        WritableRaster src = Raster.createInterleavedRaster(DataBuffer.TYPE_BYTE, pixels.length, 1, 3, null);
        for (int x = 0; x < pixels.length; x++) src.setPixel(x, 0, pixels[x]);
        ColorConvertOp transform = new ColorConvertOp(new ICC_Profile[]{srgb, xyz, linear, xyz, srgb}, null);
        WritableRaster restored = transform.filter(src, null);
        for (int x = 0; x < pixels.length; x++) {
            for (int band = 0; band < 3; band++) {
                int actual = restored.getSample(x, 0, band);
                Checks.assertTrue(Math.abs(actual - pixels[x][band]) <= 2, "abstract XYZ chain " + x + "/" + band + ": " + actual);
            }
        }
    }

    // An ICC lut8Type or lut16Type with identity curves and a two-point grid
    // that exchanges red and blue. PCS XYZ uses unsigned 1.15 coordinates.
    private static byte[] swappingTable(boolean wide) {
        int entries = wide ? 2 : 256;
        int width = wide ? 2 : 1;
        ByteBuffer table = ByteBuffer.allocate((wide ? 52 : 48) + width * (6 * entries + 24));
        table.putInt(wide ? 0x6d667432 : 0x6d667431).putInt(0);
        table.put((byte)3).put((byte)3).put((byte)2).put((byte)0);
        for (int i = 0; i < 9; i++) table.putInt(i % 4 == 0 ? 65536 : 0);
        if (wide) table.putShort((short)entries).putShort((short)entries);
        putIdentityCurves(table, wide, entries);
        for (int corner = 0; corner < 8; corner++) {
            for (int bit : new int[]{1, 2, 4}) {
                int sample = (corner & bit) == 0 ? 0 : 255;
                if (wide) table.putShort((short)(sample * 257)); else table.put((byte)sample);
            }
        }
        putIdentityCurves(table, wide, entries);
        return table.array();
    }

    private static void putIdentityCurves(ByteBuffer table, boolean wide, int entries) {
        for (int channel = 0; channel < 3; channel++) {
            for (int i = 0; i < entries; i++) {
                if (wide) table.putShort((short)(i * 65535)); else table.put((byte)i);
            }
        }
    }

    private static void checkLookupTables(boolean wide) {
        ICC_Profile profile = ICC_Profile.getInstance(ICC_Profile.getInstance(ColorSpace.CS_sRGB).getData());
        byte[] table = swappingTable(wide);
        profile.setData(ICC_Profile.icSigAToB0Tag, table);
        profile.setData(ICC_Profile.icSigBToA0Tag, table);
        ICC_ColorSpace space = new ICC_ColorSpace(ICC_Profile.getInstance(profile.getData()));
        float[] rgb = {0.125f, 0.25f, 0.375f};
        float[] xyz = space.toCIEXYZ(rgb);
        float[] restored = space.fromCIEXYZ(xyz);
        for (int i = 0; i < 3; i++) {
            Checks.assertTrue(Math.abs(xyz[i] - 2 * rgb[2 - i]) < 0.009, "forward lookup channel " + i + " value " + xyz[i]);
            Checks.assertTrue(Math.abs(restored[i] - rgb[i]) < 0.009, "inverse lookup channel " + i + " value " + restored[i]);
        }
    }
}
