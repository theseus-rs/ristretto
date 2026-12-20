public class Test {
    public static void main(String[] args) {
        int minInt = -2147483648;
        int maxInt = 2_147_483_647;
        long minLong = -9223372036854775808L;
        long maxLong = 9_223_372_036_854_775_807L;
        int bin = 0b1010_0101;
        int oct = 0_77;
        int hex = 0xCAFE_BABE;
        double hexDouble = 0x1.8p3;
        float minSubnormal = 0x0.000002P-126f;
        double minDoubleSubnormal = 0x0.0000000000001P-1022;
        System.out.println("int=" + minInt + ":" + maxInt);
        System.out.println("long=" + minLong + ":" + maxLong);
        System.out.println("radices=" + bin + ":" + oct + ":" + hex);
        System.out.println("hexDouble=" + hexDouble);
        System.out.println("subnormals=" + (minSubnormal == Float.MIN_VALUE) + ":" + (minDoubleSubnormal == Double.MIN_VALUE));
    }
}
