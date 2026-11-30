public class Test {
    public static void main(String[] args) {
        double minNormal = Double.MIN_NORMAL;
        double subnormal = minNormal / 2.0;
        if (subnormal == 0.0 || !(subnormal > 0.0 && subnormal < minNormal)) {
            throw new AssertionError("double gradual underflow: " + subnormal);
        }
        float fMinNormal = Float.MIN_NORMAL;
        float fSub = fMinNormal / 2.0f;
        if (fSub == 0.0f || !(fSub > 0.0f && fSub < fMinNormal)) {
            throw new AssertionError("float gradual underflow: " + fSub);
        }
        System.out.println("JVMS.2.8.GRADUAL_UNDERFLOW passed");
    }
}
