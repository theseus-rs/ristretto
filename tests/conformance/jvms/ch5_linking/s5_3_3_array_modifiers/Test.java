import java.lang.reflect.Modifier;

public class Test {
    public static class PublicInner {}
    protected static class ProtectedInner {}
    static class PackageInner {}
    private static class PrivateInner {}
    public interface PublicIface {}
    protected interface ProtectedIface {}
    interface PackageIface {}
    private interface PrivateIface {}

    private static void report(String label, Class<?> cls) {
        System.out.println(label + ":" + Modifier.toString(cls.getModifiers()));
    }

    public static void main(String[] args) {
        report("int[]", int[].class);
        report("Object[]", Object[].class);
        report("PublicInner[]", PublicInner[].class);
        report("ProtectedInner[]", ProtectedInner[].class);
        report("PackageInner[]", PackageInner[].class);
        report("PrivateInner[]", PrivateInner[].class);
        report("PublicIface[]", PublicIface[].class);
        report("ProtectedIface[]", ProtectedIface[].class);
        report("PackageIface[]", PackageIface[].class);
        report("PrivateIface[]", PrivateIface[].class);
        report("PackageInner[][]", PackageInner[][].class);
    }
}
