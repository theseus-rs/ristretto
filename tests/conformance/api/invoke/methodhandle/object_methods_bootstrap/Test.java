import java.lang.invoke.*;
import java.lang.runtime.ObjectMethods;
import support.Checks;

public class Test {
    static final class Point {
        final int x;
        final String label;

        Point(int x, String label) {
            this.x = x;
            this.label = label;
        }
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodHandle getX = lookup.findGetter(Point.class, "x", int.class);
        MethodHandle getLabel = lookup.findGetter(Point.class, "label", String.class);

        MethodHandle eq = ((CallSite) ObjectMethods.bootstrap(
            lookup, "equals", MethodType.methodType(boolean.class, Point.class, Object.class),
            Point.class, "x;label", getX, getLabel)).dynamicInvoker();
        MethodHandle hc = ((CallSite) ObjectMethods.bootstrap(
            lookup, "hashCode", MethodType.methodType(int.class, Point.class),
            Point.class, "x;label", getX, getLabel)).dynamicInvoker();
        MethodHandle ts = ((CallSite) ObjectMethods.bootstrap(
            lookup, "toString", MethodType.methodType(String.class, Point.class),
            Point.class, "x;label", getX, getLabel)).dynamicInvoker();

        Point p1 = new Point(3, "origin");
        Point p2 = new Point(3, "origin");
        Point p3 = new Point(4, "other");

        Checks.assertTrue((boolean) eq.invokeExact(p1, (Object) p2), "ObjectMethods equals true");
        Checks.assertFalse((boolean) eq.invokeExact(p1, (Object) p3), "ObjectMethods equals false");
        Checks.assertFalse((boolean) eq.invokeExact(p1, (Object) null), "ObjectMethods equals null");
        Checks.assertEquals((int) hc.invokeExact(p1), (int) hc.invokeExact(p2), "ObjectMethods hashCode match");
        Checks.assertEquals((String) ts.invokeExact(p1), "Point[x=3, label=origin]", "ObjectMethods toString");

        System.out.println("API.INVOKE.OBJECT_METHODS_BOOTSTRAP passed");
    }
}
