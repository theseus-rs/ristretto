import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

/** Hidden definitions with the same class-file name must retain distinct methods. */
public class Test {
    private static int secret = 99;
    static byte[] bytes(int value) throws Exception {
        ByteArrayOutputStream buffer = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(buffer);
        out.writeInt(0xcafebabe); out.writeShort(0); out.writeShort(52);
        out.writeShort(13);
        out.writeByte(1); out.writeUTF("Generated"); // 1
        out.writeByte(7); out.writeShort(1); // 2
        out.writeByte(1); out.writeUTF("java/lang/Object"); // 3
        out.writeByte(7); out.writeShort(3); // 4
        out.writeByte(1); out.writeUTF("value"); // 5
        out.writeByte(1); out.writeUTF("()I"); // 6
        out.writeByte(1); out.writeUTF("Code"); // 7
        out.writeByte(1); out.writeUTF("self"); // 8
        out.writeByte(1); out.writeUTF("()Ljava/lang/Class;"); // 9
        out.writeByte(8); out.writeShort(1); // 10: literal shares the class-name UTF-8
        out.writeByte(1); out.writeUTF("literal"); // 11
        out.writeByte(1); out.writeUTF("()Ljava/lang/String;"); // 12
        out.writeShort(0x21); out.writeShort(2); out.writeShort(4);
        out.writeShort(0); out.writeShort(0); out.writeShort(3);
        method(out, 5, 6, new byte[]{0x10, (byte) value, (byte) 0xac});
        method(out, 8, 9, new byte[]{0x12, 2, (byte) 0xb0});
        method(out, 11, 12, new byte[]{0x12, 10, (byte) 0xb0});
        out.writeShort(0);
        return buffer.toByteArray();
    }

    static void method(DataOutputStream out, int name, int descriptor, byte[] code) throws Exception {
        out.writeShort(9); out.writeShort(name); out.writeShort(descriptor);
        out.writeShort(1); out.writeShort(7); out.writeInt(12 + code.length);
        out.writeShort(1); out.writeShort(0); out.writeInt(code.length); out.write(code);
        out.writeShort(0); out.writeShort(0);
    }

    static void check(MethodHandles.Lookup lookup, Class<?> type, int expected) throws Throwable {
        MethodHandle value = lookup.findStatic(type, "value", MethodType.methodType(int.class));
        int actual = (int) value.invokeExact();
        if (actual != expected) throw new AssertionError("wrong definition: " + actual);
        MethodHandle self = lookup.findStatic(type, "self", MethodType.methodType(Class.class));
        if ((Class<?>) self.invokeExact() != type) throw new AssertionError("wrong self reference");
        MethodHandle literal = lookup.findStatic(type, "literal", MethodType.methodType(String.class));
        String name = (String) literal.invokeExact();
        if (!name.equals("Generated")) throw new AssertionError("renamed string literal: " + name);
        System.out.println("literal: " + name);
        System.out.println("value: " + actual);
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        Class<?> first = lookup.defineHiddenClass(bytes(11), false).lookupClass();
        Class<?> second = lookup.defineHiddenClass(bytes(22), false).lookupClass();
        if (first == second || first.getName().equals(second.getName())
                || !first.isHidden() || !second.isHidden()) {
            throw new AssertionError("hidden definitions must have unique identities");
        }
        MethodHandles.Lookup dynamic = lookup.defineHiddenClass(bytes(44), false, MethodHandles.Lookup.ClassOption.NESTMATE);
        Class<?> nested = dynamic.defineHiddenClass(bytes(55), false, MethodHandles.Lookup.ClassOption.NESTMATE).lookupClass();
        if (first.getNestHost() != first || dynamic.lookupClass().getNestHost() != Test.class
                || nested.getNestHost() != Test.class || !nested.isNestmateOf(Test.class))
            throw new AssertionError("hidden nest host");
        checkHiddenNestHostIgnored(lookup);
        String firstName = first.getName();
        String secondName = second.getName();
        boolean hiddenName = firstName.indexOf("/0x") > 0 && firstName.indexOf("/0x") == firstName.lastIndexOf("/0x")
                && secondName.indexOf("/0x") > 0 && secondName.indexOf("/0x") == secondName.lastIndexOf("/0x");
        boolean noPlus = !firstName.contains("+0x") && !secondName.contains("+0x");
        boolean canonicalNull = first.getCanonicalName() == null && second.getCanonicalName() == null;
        boolean simpleName = first.getSimpleName().equals(firstName) && second.getSimpleName().equals(secondName);
        System.out.println("hidden name: " + hiddenName);
        System.out.println("no plus: " + noPlus);
        System.out.println("canonical null: " + canonicalNull);
        System.out.println("simple name: " + simpleName);
        if (!hiddenName || !noPlus || !canonicalNull || !simpleName) {
            throw new AssertionError("unexpected hidden names: " + firstName + " / " + secondName);
        }
        boolean forNameFails = false;
        try {
            Class.forName(firstName);
        } catch (ClassNotFoundException expected) {
            forNameFails = true;
        }
        boolean forNameLoaderFails = false;
        try {
            Class.forName(firstName, false, ClassLoader.getSystemClassLoader());
        } catch (ClassNotFoundException expected) {
            forNameLoaderFails = true;
        }
        boolean findClassFails = false;
        try {
            MethodHandles.lookup().findClass(firstName);
        } catch (ClassNotFoundException expected) {
            findClassFails = true;
        }
        boolean loadClassFails = false;
        try {
            ClassLoader.getSystemClassLoader().loadClass(firstName);
        } catch (ClassNotFoundException expected) {
            loadClassFails = true;
        }
        System.out.println("forName fails: " + forNameFails);
        System.out.println("forName loader fails: " + forNameLoaderFails);
        System.out.println("findClass fails: " + findClassFails);
        System.out.println("loadClass fails: " + loadClassFails);
        System.out.println("package empty: " + first.getPackageName().isEmpty());
        System.out.println("type name: " + first.getTypeName().equals(firstName));
        System.out.println("enclosing null: " + (first.getEnclosingClass() == null));
        System.out.println("declaring null: " + (first.getDeclaringClass() == null));
        check(lookup, first, 11);
        check(lookup, second, 22);
        Class<?> normal = lookup.defineClass(bytes(33));
        if (normal.isHidden()) throw new AssertionError("ordinary definition marked hidden");
        check(lookup, normal, 33);
        check(lookup, first, 11);
        check(lookup, second, 22);
    }

    static byte[] nestedBytes() throws Exception {
        ByteArrayOutputStream buffer = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(buffer);
        out.writeInt(0xcafebabe); out.writeShort(0); out.writeShort(55);
        out.writeShort(15);
        out.writeByte(1); out.writeUTF("GeneratedNested"); // 1
        out.writeByte(7); out.writeShort(1); // 2 Class GeneratedNested
        out.writeByte(1); out.writeUTF("java/lang/Object"); // 3
        out.writeByte(7); out.writeShort(3); // 4 Class Object
        out.writeByte(1); out.writeUTF("Test"); // 5
        out.writeByte(7); out.writeShort(5); // 6 Class Test
        out.writeByte(1); out.writeUTF("secret"); // 7
        out.writeByte(1); out.writeUTF("I"); // 8
        out.writeByte(12); out.writeShort(7); out.writeShort(8); // 9 NameAndType secret:I
        out.writeByte(9); out.writeShort(6); out.writeShort(9); // 10 Fieldref Test.secret:I
        out.writeByte(1); out.writeUTF("readSecret"); // 11
        out.writeByte(1); out.writeUTF("()I"); // 12
        out.writeByte(1); out.writeUTF("Code"); // 13
        out.writeByte(1); out.writeUTF("NestHost"); // 14
        out.writeShort(0x21); out.writeShort(2); out.writeShort(4);
        out.writeShort(0); out.writeShort(0); out.writeShort(1);
        byte[] code = new byte[]{(byte) 0xb2, 0x00, 0x0a, (byte) 0xac};
        out.writeShort(9); out.writeShort(11); out.writeShort(12);
        out.writeShort(1); out.writeShort(13); out.writeInt(12 + code.length);
        out.writeShort(1); out.writeShort(0); out.writeInt(code.length); out.write(code);
        out.writeShort(0); out.writeShort(0);
        // NestHost attribute pointing at Test (#6)
        out.writeShort(1);
        out.writeShort(14); out.writeInt(2); out.writeShort(6);
        return buffer.toByteArray();
    }

    static void checkHiddenNestHostIgnored(MethodHandles.Lookup lookup) throws Throwable {
        byte[] nestedBytes = nestedBytes();
        // Without NESTMATE, class-file NestHost is ignored and the hidden class is its own nest host.
        MethodHandles.Lookup nonNestmateLookup = lookup.defineHiddenClass(nestedBytes, false);
        Class<?> nonNestmate = nonNestmateLookup.lookupClass();
        if (nonNestmate.getNestHost() != nonNestmate || nonNestmate.isNestmateOf(Test.class)) {
            throw new AssertionError("non-nestmate hidden class inherited class-file NestHost");
        }
        MethodHandle denied = nonNestmateLookup.findStatic(nonNestmate, "readSecret", MethodType.methodType(int.class));
        try {
            int leaked = (int) denied.invokeExact();
            throw new AssertionError("non-nestmate hidden class accessed private field: " + leaked);
        } catch (IllegalAccessError expected) {}
        try {
            nonNestmateLookup.findStaticGetter(Test.class, "secret", int.class);
            throw new AssertionError("non-nestmate hidden class lookup accessed private field");
        } catch (IllegalAccessException expected) {}

        MethodHandles.Lookup nestmateLookup = lookup.defineHiddenClass(
                nestedBytes, false, MethodHandles.Lookup.ClassOption.NESTMATE);
        Class<?> nestmate = nestmateLookup.lookupClass();
        if (nestmate.getNestHost() != Test.class || !nestmate.isNestmateOf(Test.class)) {
            throw new AssertionError("nestmate hidden class did not inherit lookup nest host");
        }
        MethodHandle allowed = nestmateLookup.findStatic(nestmate, "readSecret", MethodType.methodType(int.class));
        if ((int) allowed.invokeExact() != 99) {
            throw new AssertionError("nestmate hidden class private access failed");
        }
    }
}
