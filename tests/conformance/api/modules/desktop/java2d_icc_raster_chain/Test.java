import java.awt.color.ColorSpace;
import java.awt.color.ICC_Profile;
import java.awt.image.ColorConvertOp;
import java.awt.image.DataBuffer;
import java.awt.image.Raster;
import java.awt.image.WritableRaster;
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
        System.out.println("ICC gray raster chain passed");
    }
}
