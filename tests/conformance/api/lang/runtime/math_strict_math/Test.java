public class Test {
    public static void main(String[] args) {
        if (Math.floorDiv(-7, 3) != -3 || Math.floorMod(-7, 3) != 2) throw new AssertionError("floorDiv/Mod");
        if (!Double.isNaN(Math.sqrt(-1.0)) || Math.abs(Math.sin(0.0)) != 0.0) throw new AssertionError("fp");
        try { Math.addExact(Integer.MAX_VALUE, 1); throw new AssertionError("overflow"); }
        catch (ArithmeticException expected) {}
        try { Math.multiplyExact(Long.MAX_VALUE, 2L); throw new AssertionError("long overflow"); }
        catch (ArithmeticException expected) {}
        System.out.println("API.LANG.MATH_STRICT_MATH passed");
    }
}
