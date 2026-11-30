import java.io.InputStream;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.VarHandle;

public class Test {
    public static class Caller {
        public static FieldValue staticField;
        public FieldValue instanceField;

        public static void set(VarHandle handle, Value value) { handle.set(value); }
    }

    static class CopyLoader extends ClassLoader {
        Class<?> defineCopy(String name) throws Exception {
            try (InputStream in = Test.class.getResourceAsStream(name + ".class")) {
                if (in == null) throw new AssertionError("missing " + name);
                byte[] bytes = in.readAllBytes();
                return defineClass(name, bytes, 0, bytes.length);
            }
        }
    }

    public static void main(String[] args) throws Exception {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        CopyLoader first = new CopyLoader();
        Class<?> value = first.defineCopy("Value");
        Class<?> fieldValue = first.defineCopy("FieldValue");
        Class<?> caller = first.defineCopy("Test$Caller");
        CopyLoader second = new CopyLoader();
        Class<?> otherValue = second.defineCopy("Value");
        Class<?> otherFieldValue = second.defineCopy("FieldValue");
        Class<?> otherCaller = second.defineCopy("Test$Caller");

        // A third-loader mirror must not be accepted as a type alias for the defining loader.
        for (MethodHandles.Lookup active : new MethodHandles.Lookup[] {lookup.in(caller), lookup}) {
            try {
                active.findStatic(caller, "set", MethodType.methodType(void.class, VarHandle.class, otherValue));
                throw new AssertionError("lookup accepted a third-loader parameter type alias");
            } catch (IllegalAccessException expected) {
                if (!(expected.getCause() instanceof LinkageError)) throw expected;
            }
            try {
                active.findStaticVarHandle(caller, "staticField", otherFieldValue);
                throw new AssertionError("lookup accepted a third-loader field type alias");
            } catch (IllegalAccessException expected) {
                if (!(expected.getCause() instanceof LinkageError)) throw expected;
            }
        }

        lookup.findStatic(caller, "set", MethodType.methodType(void.class, VarHandle.class, value));
        try {
            lookup.findStatic(otherCaller, "set", MethodType.methodType(void.class, VarHandle.class, otherValue));
            throw new AssertionError("lookup accepted a conflicting definition of the parameter type");
        } catch (IllegalAccessException expected) {
            if (!(expected.getCause() instanceof LinkageError)) throw expected;
        }
        // The failed resolution must preserve the first loader constraint.
        lookup.findStatic(caller, "set", MethodType.methodType(void.class, VarHandle.class, value));
        try {
            Class.forName("Value", false, Test.class.getClassLoader());
            throw new AssertionError("late definition violated the existing constraint");
        } catch (LinkageError expected) {
            lookup.findStatic(caller, "set", MethodType.methodType(void.class, VarHandle.class, value));
        }

        // Field resolution must impose and enforce loader constraints on the field type.
        lookup.findStaticVarHandle(caller, "staticField", fieldValue);
        try {
            lookup.findStaticVarHandle(otherCaller, "staticField", otherFieldValue);
            throw new AssertionError("static VarHandle lookup accepted a conflicting field type");
        } catch (IllegalAccessException expected) {
            if (!(expected.getCause() instanceof LinkageError)) throw expected;
        }
        try {
            lookup.findVarHandle(otherCaller, "instanceField", otherFieldValue);
            throw new AssertionError("instance VarHandle lookup accepted a conflicting field type");
        } catch (IllegalAccessException expected) {
            if (!(expected.getCause() instanceof LinkageError)) throw expected;
        }
        try {
            lookup.findStaticGetter(otherCaller, "staticField", otherFieldValue);
            throw new AssertionError("static getter lookup accepted a conflicting field type");
        } catch (IllegalAccessException expected) {
            if (!(expected.getCause() instanceof LinkageError)) throw expected;
        }
        try {
            lookup.findGetter(otherCaller, "instanceField", otherFieldValue);
            throw new AssertionError("instance getter lookup accepted a conflicting field type");
        } catch (IllegalAccessException expected) {
            if (!(expected.getCause() instanceof LinkageError)) throw expected;
        }
        lookup.findStaticVarHandle(caller, "staticField", fieldValue);
        try {
            Class.forName("FieldValue", false, Test.class.getClassLoader());
            throw new AssertionError("late field-type definition violated the existing constraint");
        } catch (LinkageError expected) {
            lookup.findStaticVarHandle(caller, "staticField", fieldValue);
        }
        System.out.println("Lookup enforced the parameter and field loader constraints");
    }
}
