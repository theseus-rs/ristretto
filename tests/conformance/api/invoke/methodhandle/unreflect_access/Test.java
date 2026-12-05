import java.lang.invoke.*;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import support.Checks;
public class Test {
    private static int secret() { return 99; }
    public static int pub() { return 1; }
    public interface Named {
        default String name() { return "interface"; }
    }
    public static class Parent {
        public String name() { return "parent"; }
    }
    public static class Child extends Parent implements Named {
        public long value;
        public Child(long value) { this.value = value; }
        @Override public String name() { return "child"; }

        static void checkDirectHandles() throws Throwable {
            MethodHandles.Lookup lookup = MethodHandles.lookup();
            Method parent = Parent.class.getDeclaredMethod("name");
            Method named = Named.class.getDeclaredMethod("name");
            Child child = new Child(17);
            Checks.assertEquals("child", (String) lookup.unreflect(parent).invokeExact((Parent) child),
                    "virtual dispatch through parent");
            Checks.assertEquals("child", (String) lookup.unreflect(named).invokeExact((Named) child),
                    "virtual dispatch through interface");
            for (Method declaration : new Method[]{parent, named}) {
                MethodHandle special = lookup.unreflectSpecial(declaration, Child.class);
                String expected = declaration.equals(parent) ? "parent" : "interface";
                Checks.assertEquals(expected, (String) special.invokeExact(child), "special dispatch");
                MethodHandleInfo target = lookup.revealDirect(special);
                Checks.assertEquals(MethodHandleInfo.REF_invokeSpecial, target.getReferenceKind(), "special kind");
                Checks.assertEquals(declaration, target.reflectAs(Method.class, lookup), "special declaration");
            }
            Constructor<Child> constructor = Child.class.getConstructor(long.class);
            MethodHandle make = lookup.unreflectConstructor(constructor);
            child = (Child) make.invokeExact(42L);
            MethodHandleInfo constructorInfo = lookup.revealDirect(make);
            Checks.assertEquals(MethodHandleInfo.REF_newInvokeSpecial, constructorInfo.getReferenceKind(), "constructor kind");
            Checks.assertEquals(constructor, constructorInfo.reflectAs(Constructor.class, lookup), "constructor declaration");

            Field field = Child.class.getDeclaredField("value");
            MethodHandle get = lookup.unreflectGetter(field);
            MethodHandle set = lookup.unreflectSetter(field);
            Checks.assertEquals(42L, (long) get.invokeExact(child), "constructor value");
            set.invokeExact(child, 0x100000002L);
            Checks.assertEquals(0x100000002L, child.value, "setter preserves high bits");
            Checks.assertEquals(MethodHandleInfo.REF_getField, lookup.revealDirect(get).getReferenceKind(), "getter kind");
            Checks.assertEquals(MethodHandleInfo.REF_putField, lookup.revealDirect(set).getReferenceKind(), "setter kind");
            Checks.assertEquals(field, MethodHandles.reflectAs(Field.class, get), "field declaration");
        }
    }
    public static void main(String[] args) throws Throwable {
        Method m = Test.class.getDeclaredMethod("secret");
        MethodHandle mh = MethodHandles.lookup().unreflect(m);
        if ((int) mh.invokeExact() != 99) throw new AssertionError("unreflect");
        MethodHandleInfo info = MethodHandles.lookup().revealDirect(mh);
        if (!"secret".equals(info.getName()) || info.getReferenceKind() != MethodHandleInfo.REF_invokeStatic) {
            throw new AssertionError("revealDirect");
        }
        try {
            MethodHandles.publicLookup().findStatic(Test.class, "secret", MethodType.methodType(int.class));
            throw new AssertionError("publicLookup accessed private");
        } catch (IllegalAccessException expected) {}
        Child.checkDirectHandles();
        System.out.println("API.INVOKE.UNREFLECT_ACCESS passed");
    }
}
