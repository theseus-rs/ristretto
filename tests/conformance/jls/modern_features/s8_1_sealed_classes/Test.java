public class Test {
    sealed interface Shape permits Circle, Rect {}
    static final class Circle implements Shape {}
    static non-sealed class Rect implements Shape {}
    static class Square extends Rect {}
    public static void main(String[] args) {
        Class<?>[] permitted = Shape.class.getPermittedSubclasses();
        if (!Shape.class.isSealed() || Circle.class.isSealed() || permitted.length != 2) {
            throw new AssertionError("sealed reflection");
        }
        Shape s = new Square();
        if (!(s instanceof Rect)) throw new AssertionError("non-sealed extension");
        System.out.println("JLS.8.1.SEALED_CLASSES passed");
    }
}
