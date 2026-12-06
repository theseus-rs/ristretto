import java.awt.color.ColorSpace;
import java.awt.color.ICC_Profile;
import java.awt.color.ICC_ProfileRGB;
import java.util.Arrays;
import support.Checks;

public class Test {
    private static void reject(ICC_Profile profile, int tag, byte[] candidate) {
        byte[] before = profile.getData(tag);
        try {
            profile.setData(tag, candidate);
            throw new AssertionError("accepted invalid ICC data for " + tag);
        } catch (IllegalArgumentException expected) {
            Checks.assertTrue(Arrays.equals(before, profile.getData(tag)), "rejected update is atomic");
        }
    }

    public static void main(String[] args) {
        ICC_Profile source = ICC_Profile.getInstance(ColorSpace.CS_sRGB);
        ICC_ProfileRGB copy = (ICC_ProfileRGB) ICC_Profile.getInstance(source.getData());
        byte[] header = copy.getData(ICC_Profile.icSigHead);
        int intent = ICC_Profile.icHdrRenderingIntent + 3;
        header[intent] = 2;
        copy.setData(ICC_Profile.icSigHead, header);
        header[intent] = 4;
        reject(copy, ICC_Profile.icSigHead, header);
        reject(copy, ICC_Profile.icSigHead, Arrays.copyOf(header, 127));

        byte[] green = copy.getData(ICC_Profile.icSigGreenTRCTag);
        byte[] curve = {'c', 'u', 'r', 'v', 0, 0, 0, 0, 0, 0, 0, 1, 2, 0};
        copy.setData(ICC_Profile.icSigRedTRCTag, curve);
        reject(copy, ICC_Profile.icSigRedTRCTag, Arrays.copyOf(curve, 8));

        ICC_ProfileRGB reopened = (ICC_ProfileRGB) ICC_Profile.getInstance(copy.getData());
        Checks.assertEquals(2, (int) reopened.getData(ICC_Profile.icSigHead)[intent], "serialized rendering intent");
        Checks.assertTrue(reopened.getGamma(ICC_ProfileRGB.REDCOMPONENT) == 2.0f, "serialized red gamma");
        Checks.assertTrue(Arrays.equals(green, reopened.getData(ICC_Profile.icSigGreenTRCTag)), "independent green curve");
        Checks.assertTrue(Arrays.equals(source.getData(ICC_Profile.icSigGreenTRCTag), green), "original profile");
        System.out.println("ICC profile edits passed");
    }
}
