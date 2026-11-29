package support;

import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Zero-dependency Java 8+ JVM class-file builder for conformance tests across Java 8, 11, 17, 21, and 25.
 * Supports both valid bytecode generation and low-level structural mutation for negative JVMS Ch 4/5 tests.
 */
public final class ClassBuilder {
    // Class access flags
    public static final int ACC_PUBLIC = 0x0001;
    public static final int ACC_PRIVATE = 0x0002;
    public static final int ACC_PROTECTED = 0x0004;
    public static final int ACC_STATIC = 0x0008;
    public static final int ACC_FINAL = 0x0010;
    public static final int ACC_SUPER = 0x0020;
    public static final int ACC_SYNCHRONIZED = 0x0020;
    public static final int ACC_VOLATILE = 0x0040;
    public static final int ACC_BRIDGE = 0x0040;
    public static final int ACC_TRANSIENT = 0x0080;
    public static final int ACC_VARARGS = 0x0080;
    public static final int ACC_NATIVE = 0x0100;
    public static final int ACC_INTERFACE = 0x0200;
    public static final int ACC_ABSTRACT = 0x0400;
    public static final int ACC_STRICT = 0x0800;
    public static final int ACC_SYNTHETIC = 0x1000;
    public static final int ACC_ANNOTATION = 0x2000;
    public static final int ACC_ENUM = 0x4000;
    public static final int ACC_MODULE = 0x8000;

    // MethodHandle reference kinds
    public static final int REF_getField = 1;
    public static final int REF_getStatic = 2;
    public static final int REF_putField = 3;
    public static final int REF_putStatic = 4;
    public static final int REF_invokeVirtual = 5;
    public static final int REF_invokeStatic = 6;
    public static final int REF_invokeSpecial = 7;
    public static final int REF_newInvokeSpecial = 8;
    public static final int REF_invokeInterface = 9;

    // Constant pool tags
    public static final int TAG_UTF8 = 1;
    public static final int TAG_INTEGER = 3;
    public static final int TAG_FLOAT = 4;
    public static final int TAG_LONG = 5;
    public static final int TAG_DOUBLE = 6;
    public static final int TAG_CLASS = 7;
    public static final int TAG_STRING = 8;
    public static final int TAG_FIELDREF = 9;
    public static final int TAG_METHODREF = 10;
    public static final int TAG_INTERFACE_METHODREF = 11;
    public static final int TAG_NAME_AND_TYPE = 12;
    public static final int TAG_METHOD_HANDLE = 15;
    public static final int TAG_METHOD_TYPE = 16;
    public static final int TAG_DYNAMIC = 17;
    public static final int TAG_INVOKE_DYNAMIC = 18;
    public static final int TAG_MODULE = 19;
    public static final int TAG_PACKAGE = 20;

    private int magic = 0xCAFEBABE;
    private int minorVersion = 0;
    private int majorVersion = 52; // Java 8 default
    private int accessFlags = ACC_PUBLIC | ACC_SUPER;
    private final ConstantPool cp = new ConstantPool();
    private int thisClassIndex;
    private int superClassIndex;
    private final List<Integer> interfaces = new ArrayList<>();
    private final List<Member> fields = new ArrayList<>();
    private final List<Member> methods = new ArrayList<>();
    private final List<Attribute> attributes = new ArrayList<>();
    private final List<BootstrapMethod> bootstrapMethods = new ArrayList<>();

    public interface CodeConsumer {
        void accept(CodeBuilder code);
    }

    public static final class Attribute {
        public final int nameIndex;
        public final byte[] info;

        public Attribute(int nameIndex, byte[] info) {
            this.nameIndex = nameIndex;
            this.info = info;
        }
    }

    public static final class Member {
        public final int accessFlags;
        public final int nameIndex;
        public final int descriptorIndex;
        public final List<Attribute> attributes = new ArrayList<>();

        Member(int accessFlags, int nameIndex, int descriptorIndex) {
            this.accessFlags = accessFlags;
            this.nameIndex = nameIndex;
            this.descriptorIndex = descriptorIndex;
        }
    }

    private static final class BootstrapMethod {
        final int methodHandleIndex;
        final int[] argumentIndices;

        BootstrapMethod(int methodHandleIndex, int[] argumentIndices) {
            this.methodHandleIndex = methodHandleIndex;
            this.argumentIndices = argumentIndices;
        }
    }

    public static final class ConstantPool {
        private final List<byte[]> entries = new ArrayList<>();
        private final Map<String, Integer> cache = new LinkedHashMap<>();
        private int nextIndex = 1;

        public int count() {
            return nextIndex;
        }

        public int addRaw(byte[] rawEntry, boolean wide) {
            int idx = nextIndex;
            entries.add(rawEntry);
            nextIndex += wide ? 2 : 1;
            return idx;
        }

        private int intern(String key, byte[] rawEntry, boolean wide) {
            Integer existing = cache.get(key);
            if (existing != null) {
                return existing;
            }
            int idx = addRaw(rawEntry, wide);
            cache.put(key, idx);
            return idx;
        }

        public int utf8(String value) {
            String key = "U:" + value;
            Integer existing = cache.get(key);
            if (existing != null) {
                return existing;
            }
            byte[] encoded = encodeModifiedUtf8(value);
            ByteArrayOutputStream baos = new ByteArrayOutputStream(3 + encoded.length);
            baos.write(TAG_UTF8);
            baos.write((encoded.length >>> 8) & 0xFF);
            baos.write(encoded.length & 0xFF);
            baos.write(encoded, 0, encoded.length);
            return intern(key, baos.toByteArray(), false);
        }

        public int utf8Raw(byte[] rawBytes) {
            ByteArrayOutputStream baos = new ByteArrayOutputStream(3 + rawBytes.length);
            baos.write(TAG_UTF8);
            baos.write((rawBytes.length >>> 8) & 0xFF);
            baos.write(rawBytes.length & 0xFF);
            baos.write(rawBytes, 0, rawBytes.length);
            return addRaw(baos.toByteArray(), false);
        }

        public int integer(int value) {
            return intern("I:" + value, tagU4(TAG_INTEGER, value), false);
        }

        public int floatVal(float value) {
            int bits = Float.floatToRawIntBits(value);
            return intern("F:" + bits, tagU4(TAG_FLOAT, bits), false);
        }

        public int longVal(long value) {
            return intern("L:" + value, tagU8(TAG_LONG, value), true);
        }

        public int doubleVal(double value) {
            long bits = Double.doubleToRawLongBits(value);
            return intern("D:" + bits, tagU8(TAG_DOUBLE, bits), true);
        }

        public int classInfo(String internalName) {
            int nameIdx = utf8(internalName);
            return intern("C:" + nameIdx, tagU2(TAG_CLASS, nameIdx), false);
        }

        public int string(String value) {
            int utfIdx = utf8(value);
            return intern("S:" + utfIdx, tagU2(TAG_STRING, utfIdx), false);
        }

        public int nameAndType(String name, String descriptor) {
            int n = utf8(name);
            int d = utf8(descriptor);
            return intern("NT:" + n + ":" + d, tagU2U2(TAG_NAME_AND_TYPE, n, d), false);
        }

        public int fieldRef(String owner, String name, String descriptor) {
            int c = classInfo(owner);
            int nt = nameAndType(name, descriptor);
            return intern("FR:" + c + ":" + nt, tagU2U2(TAG_FIELDREF, c, nt), false);
        }

        public int methodRef(String owner, String name, String descriptor) {
            int c = classInfo(owner);
            int nt = nameAndType(name, descriptor);
            return intern("MR:" + c + ":" + nt, tagU2U2(TAG_METHODREF, c, nt), false);
        }

        public int interfaceMethodRef(String owner, String name, String descriptor) {
            int c = classInfo(owner);
            int nt = nameAndType(name, descriptor);
            return intern("IMR:" + c + ":" + nt, tagU2U2(TAG_INTERFACE_METHODREF, c, nt), false);
        }

        public int methodHandle(int refKind, int refIndex) {
            byte[] buf = new byte[] {
                (byte) TAG_METHOD_HANDLE,
                (byte) refKind,
                (byte) ((refIndex >>> 8) & 0xFF),
                (byte) (refIndex & 0xFF)
            };
            return intern("MH:" + refKind + ":" + refIndex, buf, false);
        }

        public int methodType(String descriptor) {
            int d = utf8(descriptor);
            return intern("MT:" + d, tagU2(TAG_METHOD_TYPE, d), false);
        }

        public int dynamic(int bsmIndex, String name, String descriptor) {
            int nt = nameAndType(name, descriptor);
            return intern("DYN:" + bsmIndex + ":" + nt, tagU2U2(TAG_DYNAMIC, bsmIndex, nt), false);
        }

        public int invokeDynamic(int bsmIndex, String name, String descriptor) {
            int nt = nameAndType(name, descriptor);
            return intern("INDY:" + bsmIndex + ":" + nt, tagU2U2(TAG_INVOKE_DYNAMIC, bsmIndex, nt), false);
        }

        public int module(String name) {
            int n = utf8(name);
            return intern("MOD:" + n, tagU2(TAG_MODULE, n), false);
        }

        public int packageInfo(String name) {
            int n = utf8(name);
            return intern("PKG:" + n, tagU2(TAG_PACKAGE, n), false);
        }

        void writeTo(DataOutputStream out) throws IOException {
            out.writeShort(nextIndex);
            for (byte[] entry : entries) {
                out.write(entry);
            }
        }

        private static byte[] tagU2(int tag, int v) {
            return new byte[] { (byte) tag, (byte) ((v >>> 8) & 0xFF), (byte) (v & 0xFF) };
        }

        private static byte[] tagU2U2(int tag, int a, int b) {
            return new byte[] {
                (byte) tag,
                (byte) ((a >>> 8) & 0xFF), (byte) (a & 0xFF),
                (byte) ((b >>> 8) & 0xFF), (byte) (b & 0xFF)
            };
        }

        private static byte[] tagU4(int tag, int v) {
            return new byte[] {
                (byte) tag,
                (byte) ((v >>> 24) & 0xFF),
                (byte) ((v >>> 16) & 0xFF),
                (byte) ((v >>> 8) & 0xFF),
                (byte) (v & 0xFF)
            };
        }

        private static byte[] tagU8(int tag, long v) {
            return new byte[] {
                (byte) tag,
                (byte) ((v >>> 56) & 0xFF),
                (byte) ((v >>> 48) & 0xFF),
                (byte) ((v >>> 40) & 0xFF),
                (byte) ((v >>> 32) & 0xFF),
                (byte) ((v >>> 24) & 0xFF),
                (byte) ((v >>> 16) & 0xFF),
                (byte) ((v >>> 8) & 0xFF),
                (byte) (v & 0xFF)
            };
        }

        private static byte[] encodeModifiedUtf8(String s) {
            ByteArrayOutputStream out = new ByteArrayOutputStream(s.length());
            for (int i = 0; i < s.length(); i++) {
                char c = s.charAt(i);
                if (c >= 0x0001 && c <= 0x007F) {
                    out.write(c);
                } else if (c == 0x0000 || (c >= 0x0080 && c <= 0x07FF)) {
                    out.write(0xC0 | ((c >> 6) & 0x1F));
                    out.write(0x80 | (c & 0x3F));
                } else {
                    out.write(0xE0 | ((c >> 12) & 0x0F));
                    out.write(0x80 | ((c >> 6) & 0x3F));
                    out.write(0x80 | (c & 0x3F));
                }
            }
            return out.toByteArray();
        }
    }

    public ClassBuilder(String internalName) {
        this.thisClassIndex = cp.classInfo(internalName);
        this.superClassIndex = cp.classInfo("java/lang/Object");
    }

    public static ClassBuilder of(String internalName) {
        return new ClassBuilder(internalName);
    }

    public ConstantPool cp() {
        return cp;
    }

    public ClassBuilder magic(int magic) {
        this.magic = magic;
        return this;
    }

    public ClassBuilder version(int major, int minor) {
        this.majorVersion = major;
        this.minorVersion = minor;
        return this;
    }

    public ClassBuilder majorVersion(int major) {
        this.majorVersion = major;
        return this;
    }

    public ClassBuilder minorVersion(int minor) {
        this.minorVersion = minor;
        return this;
    }

    public ClassBuilder access(int accessFlags) {
        this.accessFlags = accessFlags;
        return this;
    }

    public ClassBuilder thisClassIndex(int index) {
        this.thisClassIndex = index;
        return this;
    }

    public ClassBuilder superClass(String internalName) {
        this.superClassIndex = (internalName == null) ? 0 : cp.classInfo(internalName);
        return this;
    }

    public ClassBuilder superClassIndex(int index) {
        this.superClassIndex = index;
        return this;
    }

    public ClassBuilder addInterface(String internalName) {
        this.interfaces.add(cp.classInfo(internalName));
        return this;
    }

    public ClassBuilder addInterfaceIndex(int index) {
        this.interfaces.add(index);
        return this;
    }

    public ClassBuilder withDefaultConstructor() {
        return withMethod(ACC_PUBLIC, "<init>", "()V", 1, 1, c -> c
            .aload(0)
            .invokespecial("java/lang/Object", "<init>", "()V")
            .returnVoid());
    }

    public Member addField(int access, String name, String descriptor) {
        Member m = new Member(access, cp.utf8(name), cp.utf8(descriptor));
        fields.add(m);
        return m;
    }

    public ClassBuilder withField(int access, String name, String descriptor) {
        addField(access, name, descriptor);
        return this;
    }

    public ClassBuilder withConstantField(int access, String name, String descriptor, int constantPoolIndex) {
        Member m = addField(access, name, descriptor);
        m.attributes.add(new Attribute(cp.utf8("ConstantValue"), u2Bytes(constantPoolIndex)));
        return this;
    }

    public Member addMethod(int access, String name, String descriptor) {
        Member m = new Member(access, cp.utf8(name), cp.utf8(descriptor));
        methods.add(m);
        return m;
    }

    public ClassBuilder withAbstractMethod(int access, String name, String descriptor) {
        addMethod(access, name, descriptor);
        return this;
    }

    public ClassBuilder withMethod(int access, String name, String descriptor, int maxStack, int maxLocals, CodeConsumer body) {
        Member m = addMethod(access, name, descriptor);
        CodeBuilder cb = new CodeBuilder(cp, maxStack, maxLocals);
        body.accept(cb);
        m.attributes.add(new Attribute(cp.utf8("Code"), cb.toAttributeBytes()));
        return this;
    }

    public ClassBuilder withMethodRawCode(int access, String name, String descriptor, int maxStack, int maxLocals, byte[] rawCode) {
        Member m = addMethod(access, name, descriptor);
        CodeBuilder cb = new CodeBuilder(cp, maxStack, maxLocals);
        cb.raw(rawCode);
        m.attributes.add(new Attribute(cp.utf8("Code"), cb.toAttributeBytes()));
        return this;
    }

    public int addBootstrapMethod(int methodHandleIndex, int... argIndices) {
        int idx = bootstrapMethods.size();
        bootstrapMethods.add(new BootstrapMethod(methodHandleIndex, argIndices));
        return idx;
    }

    public ClassBuilder withAttribute(String name, byte[] info) {
        attributes.add(new Attribute(cp.utf8(name), info));
        return this;
    }

    public ClassBuilder withNestHost(String hostInternalName) {
        return withAttribute("NestHost", u2Bytes(cp.classInfo(hostInternalName)));
    }

    public ClassBuilder withNestMembers(String... memberInternalNames) {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        writeU2(baos, memberInternalNames.length);
        for (String name : memberInternalNames) {
            writeU2(baos, cp.classInfo(name));
        }
        return withAttribute("NestMembers", baos.toByteArray());
    }

    public ClassBuilder withPermittedSubclasses(String... subclassInternalNames) {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        writeU2(baos, subclassInternalNames.length);
        for (String name : subclassInternalNames) {
            writeU2(baos, cp.classInfo(name));
        }
        return withAttribute("PermittedSubclasses", baos.toByteArray());
    }

    public ClassBuilder withSourceFile(String filename) {
        return withAttribute("SourceFile", u2Bytes(cp.utf8(filename)));
    }

    public ClassBuilder withSignature(String signature) {
        return withAttribute("Signature", u2Bytes(cp.utf8(signature)));
    }

    public byte[] build() {
        List<Attribute> allAttributes = new ArrayList<>(attributes);
        if (!bootstrapMethods.isEmpty()) {
            ByteArrayOutputStream bsm = new ByteArrayOutputStream();
            writeU2(bsm, bootstrapMethods.size());
            for (BootstrapMethod b : bootstrapMethods) {
                writeU2(bsm, b.methodHandleIndex);
                writeU2(bsm, b.argumentIndices.length);
                for (int arg : b.argumentIndices) {
                    writeU2(bsm, arg);
                }
            }
            allAttributes.add(new Attribute(cp.utf8("BootstrapMethods"), bsm.toByteArray()));
        }

        ByteArrayOutputStream baos = new ByteArrayOutputStream(512);
        DataOutputStream out = new DataOutputStream(baos);
        try {
            out.writeInt(magic);
            out.writeShort(minorVersion);
            out.writeShort(majorVersion);
            cp.writeTo(out);
            out.writeShort(accessFlags);
            out.writeShort(thisClassIndex);
            out.writeShort(superClassIndex);
            out.writeShort(interfaces.size());
            for (int iface : interfaces) {
                out.writeShort(iface);
            }
            out.writeShort(fields.size());
            for (Member f : fields) {
                writeMember(out, f);
            }
            out.writeShort(methods.size());
            for (Member m : methods) {
                writeMember(out, m);
            }
            out.writeShort(allAttributes.size());
            for (Attribute a : allAttributes) {
                out.writeShort(a.nameIndex);
                out.writeInt(a.info.length);
                out.write(a.info);
            }
            out.flush();
            return baos.toByteArray();
        } catch (IOException e) {
            throw new AssertionError(e);
        }
    }

    private static void writeMember(DataOutputStream out, Member m) throws IOException {
        out.writeShort(m.accessFlags);
        out.writeShort(m.nameIndex);
        out.writeShort(m.descriptorIndex);
        out.writeShort(m.attributes.size());
        for (Attribute a : m.attributes) {
            out.writeShort(a.nameIndex);
            out.writeInt(a.info.length);
            out.write(a.info);
        }
    }

    // Raw byte mutation utilities for malformed class-file conformance tests
    public static byte[] patchU1(byte[] bytes, int offset, int value) {
        byte[] copy = Arrays.copyOf(bytes, bytes.length);
        copy[offset] = (byte) (value & 0xFF);
        return copy;
    }

    public static byte[] patchU2(byte[] bytes, int offset, int value) {
        byte[] copy = Arrays.copyOf(bytes, bytes.length);
        copy[offset] = (byte) ((value >>> 8) & 0xFF);
        copy[offset + 1] = (byte) (value & 0xFF);
        return copy;
    }

    public static byte[] patchU4(byte[] bytes, int offset, int value) {
        byte[] copy = Arrays.copyOf(bytes, bytes.length);
        copy[offset] = (byte) ((value >>> 24) & 0xFF);
        copy[offset + 1] = (byte) ((value >>> 16) & 0xFF);
        copy[offset + 2] = (byte) ((value >>> 8) & 0xFF);
        copy[offset + 3] = (byte) (value & 0xFF);
        return copy;
    }

    public static byte[] truncate(byte[] bytes, int newLength) {
        return Arrays.copyOf(bytes, newLength);
    }

    public static byte[] append(byte[] bytes, byte... extra) {
        byte[] copy = Arrays.copyOf(bytes, bytes.length + extra.length);
        System.arraycopy(extra, 0, copy, bytes.length, extra.length);
        return copy;
    }

    public static byte[] u2Bytes(int value) {
        return new byte[] { (byte) ((value >>> 8) & 0xFF), (byte) (value & 0xFF) };
    }

    public static void writeU2(ByteArrayOutputStream out, int value) {
        out.write((value >>> 8) & 0xFF);
        out.write(value & 0xFF);
    }

    public static void writeU4(ByteArrayOutputStream out, int value) {
        out.write((value >>> 24) & 0xFF);
        out.write((value >>> 16) & 0xFF);
        out.write((value >>> 8) & 0xFF);
        out.write(value & 0xFF);
    }
}
