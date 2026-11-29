package support;

import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

/**
 * Fluent JVM bytecode emitter compatible with Java 8 through Java 25.
 * Supports labels (branch fixups), exception handlers, custom Code attributes (e.g. StackMapTable),
 * and direct raw opcode emission.
 */
public final class CodeBuilder {
    public static final class Label {
        int position = -1;
    }

    private static final class Patch {
        final int opcodePos;
        final int operandPos;
        final Label target;
        final boolean wide;

        Patch(int opcodePos, int operandPos, Label target, boolean wide) {
            this.opcodePos = opcodePos;
            this.operandPos = operandPos;
            this.target = target;
            this.wide = wide;
        }
    }

    private static final class ExceptionEntry {
        final Label start;
        final Label end;
        final Label handler;
        final int catchTypeIndex;

        ExceptionEntry(Label start, Label end, Label handler, int catchTypeIndex) {
            this.start = start;
            this.end = end;
            this.handler = handler;
            this.catchTypeIndex = catchTypeIndex;
        }
    }

    private final ClassBuilder.ConstantPool cp;
    private int maxStack;
    private int maxLocals;
    private final ByteArrayOutputStream code = new ByteArrayOutputStream();
    private final List<Patch> patches = new ArrayList<>();
    private final List<ExceptionEntry> exceptions = new ArrayList<>();
    private final List<ClassBuilder.Attribute> codeAttributes = new ArrayList<>();
    private final List<Label> sameFrameLabels = new ArrayList<>();

    public CodeBuilder(ClassBuilder.ConstantPool cp, int maxStack, int maxLocals) {
        this.cp = cp;
        this.maxStack = maxStack;
        this.maxLocals = maxLocals;
    }

    /** Record branch target labels that have an empty operand stack and initial locals for StackMapTable. */
    public CodeBuilder sameFrames(Label... targets) {
        for (Label t : targets) {
            sameFrameLabels.add(t);
        }
        return this;
    }

    public ClassBuilder.ConstantPool cp() {
        return cp;
    }

    public int pc() {
        return code.size();
    }

    public Label newLabel() {
        return new Label();
    }

    public CodeBuilder label(Label label) {
        if (label.position != -1) {
            throw new IllegalStateException("Label already bound");
        }
        label.position = code.size();
        return this;
    }

    public CodeBuilder maxStack(int maxStack) {
        this.maxStack = maxStack;
        return this;
    }

    public CodeBuilder maxLocals(int maxLocals) {
        this.maxLocals = maxLocals;
        return this;
    }

    public CodeBuilder tryCatch(Label start, Label end, Label handler, String exceptionInternalName) {
        int catchType = (exceptionInternalName == null) ? 0 : cp.classInfo(exceptionInternalName);
        exceptions.add(new ExceptionEntry(start, end, handler, catchType));
        return this;
    }

    public CodeBuilder withCodeAttribute(String name, byte[] info) {
        codeAttributes.add(new ClassBuilder.Attribute(cp.utf8(name), info));
        return this;
    }

    public CodeBuilder raw(byte... bytes) {
        code.write(bytes, 0, bytes.length);
        return this;
    }

    public CodeBuilder u1(int v) {
        code.write(v & 0xFF);
        return this;
    }

    public CodeBuilder u2(int v) {
        code.write((v >>> 8) & 0xFF);
        code.write(v & 0xFF);
        return this;
    }

    public CodeBuilder u4(int v) {
        code.write((v >>> 24) & 0xFF);
        code.write((v >>> 16) & 0xFF);
        code.write((v >>> 8) & 0xFF);
        code.write(v & 0xFF);
        return this;
    }

    // Constants
    public CodeBuilder nop() { return u1(0x00); }
    public CodeBuilder aconstNull() { return u1(0x01); }
    public CodeBuilder iconst(int v) {
        if (v >= -1 && v <= 5) return u1(0x03 + v);
        if (v >= Byte.MIN_VALUE && v <= Byte.MAX_VALUE) return bipush(v);
        if (v >= Short.MIN_VALUE && v <= Short.MAX_VALUE) return sipush(v);
        return ldcInt(v);
    }
    public CodeBuilder lconst(long v) {
        if (v == 0L) return u1(0x09);
        if (v == 1L) return u1(0x0A);
        return ldc2w(cp.longVal(v));
    }
    public CodeBuilder fconst(float v) {
        if (Float.floatToRawIntBits(v) == Float.floatToRawIntBits(0.0f)) return u1(0x0B);
        if (v == 1.0f) return u1(0x0C);
        if (v == 2.0f) return u1(0x0D);
        return ldc(cp.floatVal(v));
    }
    public CodeBuilder dconst(double v) {
        if (Double.doubleToRawLongBits(v) == Double.doubleToRawLongBits(0.0d)) return u1(0x0E);
        if (v == 1.0d) return u1(0x0F);
        return ldc2w(cp.doubleVal(v));
    }
    public CodeBuilder bipush(int b) { return u1(0x10).u1(b); }
    public CodeBuilder sipush(int s) { return u1(0x11).u2(s); }
    public CodeBuilder ldc(int cpIndex) {
        if (cpIndex <= 0xFF) return u1(0x12).u1(cpIndex);
        return u1(0x13).u2(cpIndex);
    }
    public CodeBuilder ldcInt(int v) { return ldc(cp.integer(v)); }
    public CodeBuilder ldcString(String s) { return ldc(cp.string(s)); }
    public CodeBuilder ldcClass(String internalName) { return ldc(cp.classInfo(internalName)); }
    public CodeBuilder ldcw(int cpIndex) { return u1(0x13).u2(cpIndex); }
    public CodeBuilder ldc2w(int cpIndex) { return u1(0x14).u2(cpIndex); }

    // Loads
    public CodeBuilder iload(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x1A + idx);
        if (idx <= 0xFF) return u1(0x15).u1(idx);
        return u1(0xC4).u1(0x15).u2(idx);
    }
    public CodeBuilder lload(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x1E + idx);
        if (idx <= 0xFF) return u1(0x16).u1(idx);
        return u1(0xC4).u1(0x16).u2(idx);
    }
    public CodeBuilder fload(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x22 + idx);
        if (idx <= 0xFF) return u1(0x17).u1(idx);
        return u1(0xC4).u1(0x17).u2(idx);
    }
    public CodeBuilder dload(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x26 + idx);
        if (idx <= 0xFF) return u1(0x18).u1(idx);
        return u1(0xC4).u1(0x18).u2(idx);
    }
    public CodeBuilder aload(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x2A + idx);
        if (idx <= 0xFF) return u1(0x19).u1(idx);
        return u1(0xC4).u1(0x19).u2(idx);
    }

    // Array loads
    public CodeBuilder iaload() { return u1(0x2E); }
    public CodeBuilder laload() { return u1(0x2F); }
    public CodeBuilder faload() { return u1(0x30); }
    public CodeBuilder daload() { return u1(0x31); }
    public CodeBuilder aaload() { return u1(0x32); }
    public CodeBuilder baload() { return u1(0x33); }
    public CodeBuilder caload() { return u1(0x34); }
    public CodeBuilder saload() { return u1(0x35); }

    // Stores
    public CodeBuilder istore(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x3B + idx);
        if (idx <= 0xFF) return u1(0x36).u1(idx);
        return u1(0xC4).u1(0x36).u2(idx);
    }
    public CodeBuilder lstore(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x3F + idx);
        if (idx <= 0xFF) return u1(0x37).u1(idx);
        return u1(0xC4).u1(0x37).u2(idx);
    }
    public CodeBuilder fstore(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x43 + idx);
        if (idx <= 0xFF) return u1(0x38).u1(idx);
        return u1(0xC4).u1(0x38).u2(idx);
    }
    public CodeBuilder dstore(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x47 + idx);
        if (idx <= 0xFF) return u1(0x39).u1(idx);
        return u1(0xC4).u1(0x39).u2(idx);
    }
    public CodeBuilder astore(int idx) {
        if (idx >= 0 && idx <= 3) return u1(0x4B + idx);
        if (idx <= 0xFF) return u1(0x3A).u1(idx);
        return u1(0xC4).u1(0x3A).u2(idx);
    }

    // Array stores
    public CodeBuilder iastore() { return u1(0x4F); }
    public CodeBuilder lastore() { return u1(0x50); }
    public CodeBuilder fastore() { return u1(0x51); }
    public CodeBuilder dastore() { return u1(0x52); }
    public CodeBuilder aastore() { return u1(0x53); }
    public CodeBuilder bastore() { return u1(0x54); }
    public CodeBuilder castore() { return u1(0x55); }
    public CodeBuilder sastore() { return u1(0x56); }

    // Stack
    public CodeBuilder pop() { return u1(0x57); }
    public CodeBuilder pop2() { return u1(0x58); }
    public CodeBuilder dup() { return u1(0x59); }
    public CodeBuilder dupX1() { return u1(0x5A); }
    public CodeBuilder dupX2() { return u1(0x5B); }
    public CodeBuilder dup2() { return u1(0x5C); }
    public CodeBuilder dup2X1() { return u1(0x5D); }
    public CodeBuilder dup2X2() { return u1(0x5E); }
    public CodeBuilder swap() { return u1(0x5F); }

    // Arithmetic / Bitwise
    public CodeBuilder iadd() { return u1(0x60); }
    public CodeBuilder ladd() { return u1(0x61); }
    public CodeBuilder fadd() { return u1(0x62); }
    public CodeBuilder dadd() { return u1(0x63); }
    public CodeBuilder isub() { return u1(0x64); }
    public CodeBuilder lsub() { return u1(0x65); }
    public CodeBuilder fsub() { return u1(0x66); }
    public CodeBuilder dsub() { return u1(0x67); }
    public CodeBuilder imul() { return u1(0x68); }
    public CodeBuilder lmul() { return u1(0x69); }
    public CodeBuilder fmul() { return u1(0x6A); }
    public CodeBuilder dmul() { return u1(0x6B); }
    public CodeBuilder idiv() { return u1(0x6C); }
    public CodeBuilder ldiv() { return u1(0x6D); }
    public CodeBuilder fdiv() { return u1(0x6E); }
    public CodeBuilder ddiv() { return u1(0x6F); }
    public CodeBuilder irem() { return u1(0x70); }
    public CodeBuilder lrem() { return u1(0x71); }
    public CodeBuilder frem() { return u1(0x72); }
    public CodeBuilder drem() { return u1(0x73); }
    public CodeBuilder ineg() { return u1(0x74); }
    public CodeBuilder lneg() { return u1(0x75); }
    public CodeBuilder fneg() { return u1(0x76); }
    public CodeBuilder dneg() { return u1(0x77); }
    public CodeBuilder ishl() { return u1(0x78); }
    public CodeBuilder lshl() { return u1(0x79); }
    public CodeBuilder ishr() { return u1(0x7A); }
    public CodeBuilder lshr() { return u1(0x7B); }
    public CodeBuilder iushr() { return u1(0x7C); }
    public CodeBuilder lushr() { return u1(0x7D); }
    public CodeBuilder iand() { return u1(0x7E); }
    public CodeBuilder land() { return u1(0x7F); }
    public CodeBuilder ior() { return u1(0x80); }
    public CodeBuilder lor() { return u1(0x81); }
    public CodeBuilder ixor() { return u1(0x82); }
    public CodeBuilder lxor() { return u1(0x83); }
    public CodeBuilder iinc(int idx, int delta) {
        if (idx <= 0xFF && delta >= Byte.MIN_VALUE && delta <= Byte.MAX_VALUE) {
            return u1(0x84).u1(idx).u1(delta);
        }
        return u1(0xC4).u1(0x84).u2(idx).u2(delta);
    }

    // Conversions
    public CodeBuilder i2l() { return u1(0x85); }
    public CodeBuilder i2f() { return u1(0x86); }
    public CodeBuilder i2d() { return u1(0x87); }
    public CodeBuilder l2i() { return u1(0x88); }
    public CodeBuilder l2f() { return u1(0x89); }
    public CodeBuilder l2d() { return u1(0x8A); }
    public CodeBuilder f2i() { return u1(0x8B); }
    public CodeBuilder f2l() { return u1(0x8C); }
    public CodeBuilder f2d() { return u1(0x8D); }
    public CodeBuilder d2i() { return u1(0x8E); }
    public CodeBuilder d2l() { return u1(0x8F); }
    public CodeBuilder d2f() { return u1(0x90); }
    public CodeBuilder i2b() { return u1(0x91); }
    public CodeBuilder i2c() { return u1(0x92); }
    public CodeBuilder i2s() { return u1(0x93); }

    // Comparisons & branches
    public CodeBuilder lcmp() { return u1(0x94); }
    public CodeBuilder fcmpl() { return u1(0x95); }
    public CodeBuilder fcmpg() { return u1(0x96); }
    public CodeBuilder dcmpl() { return u1(0x97); }
    public CodeBuilder dcmpg() { return u1(0x98); }

    private CodeBuilder branch(int opcode, Label target) {
        int opPos = code.size();
        u1(opcode);
        int operandPos = code.size();
        u2(0);
        patches.add(new Patch(opPos, operandPos, target, false));
        return this;
    }

    private CodeBuilder branchWide(int opcode, Label target) {
        int opPos = code.size();
        u1(opcode);
        int operandPos = code.size();
        u4(0);
        patches.add(new Patch(opPos, operandPos, target, true));
        return this;
    }

    public CodeBuilder ifeq(Label target) { return branch(0x99, target); }
    public CodeBuilder ifne(Label target) { return branch(0x9A, target); }
    public CodeBuilder iflt(Label target) { return branch(0x9B, target); }
    public CodeBuilder ifge(Label target) { return branch(0x9C, target); }
    public CodeBuilder ifgt(Label target) { return branch(0x9D, target); }
    public CodeBuilder ifle(Label target) { return branch(0x9E, target); }
    public CodeBuilder ifIcmpeq(Label target) { return branch(0x9F, target); }
    public CodeBuilder ifIcmpne(Label target) { return branch(0xA0, target); }
    public CodeBuilder ifIcmplt(Label target) { return branch(0xA1, target); }
    public CodeBuilder ifIcmpge(Label target) { return branch(0xA2, target); }
    public CodeBuilder ifIcmpgt(Label target) { return branch(0xA3, target); }
    public CodeBuilder ifIcmple(Label target) { return branch(0xA4, target); }
    public CodeBuilder ifAcmpeq(Label target) { return branch(0xA5, target); }
    public CodeBuilder ifAcmpne(Label target) { return branch(0xA6, target); }
    public CodeBuilder gotoLabel(Label target) { return branch(0xA7, target); }
    public CodeBuilder jsr(Label target) { return branch(0xA8, target); }
    public CodeBuilder ret(int idx) {
        if (idx <= 0xFF) return u1(0xA9).u1(idx);
        return u1(0xC4).u1(0xA9).u2(idx);
    }

    public CodeBuilder tableswitch(int low, int high, Label defaultTarget, Label... targets) {
        int opPos = code.size();
        u1(0xAA);
        while (code.size() % 4 != 0) u1(0);
        int defPos = code.size();
        u4(0);
        patches.add(new Patch(opPos, defPos, defaultTarget, true));
        u4(low);
        u4(high);
        for (Label t : targets) {
            int pos = code.size();
            u4(0);
            patches.add(new Patch(opPos, pos, t, true));
        }
        return this;
    }

    public CodeBuilder lookupswitch(Label defaultTarget, int[] keys, Label[] targets) {
        int opPos = code.size();
        u1(0xAB);
        while (code.size() % 4 != 0) u1(0);
        int defPos = code.size();
        u4(0);
        patches.add(new Patch(opPos, defPos, defaultTarget, true));
        u4(keys.length);
        for (int i = 0; i < keys.length; i++) {
            u4(keys[i]);
            int pos = code.size();
            u4(0);
            patches.add(new Patch(opPos, pos, targets[i], true));
        }
        return this;
    }

    // Returns
    public CodeBuilder ireturn() { return u1(0xAC); }
    public CodeBuilder lreturn() { return u1(0xAD); }
    public CodeBuilder freturn() { return u1(0xAE); }
    public CodeBuilder dreturn() { return u1(0xAF); }
    public CodeBuilder areturn() { return u1(0xB0); }
    public CodeBuilder returnVoid() { return u1(0xB1); }

    // Fields & Methods
    public CodeBuilder getstatic(String owner, String name, String desc) {
        return u1(0xB2).u2(cp.fieldRef(owner, name, desc));
    }
    public CodeBuilder putstatic(String owner, String name, String desc) {
        return u1(0xB3).u2(cp.fieldRef(owner, name, desc));
    }
    public CodeBuilder getfield(String owner, String name, String desc) {
        return u1(0xB4).u2(cp.fieldRef(owner, name, desc));
    }
    public CodeBuilder putfield(String owner, String name, String desc) {
        return u1(0xB5).u2(cp.fieldRef(owner, name, desc));
    }
    public CodeBuilder invokevirtual(String owner, String name, String desc) {
        return u1(0xB6).u2(cp.methodRef(owner, name, desc));
    }
    public CodeBuilder invokespecial(String owner, String name, String desc) {
        return u1(0xB7).u2(cp.methodRef(owner, name, desc));
    }
    public CodeBuilder invokespecialInterface(String owner, String name, String desc) {
        return u1(0xB7).u2(cp.interfaceMethodRef(owner, name, desc));
    }
    public CodeBuilder invokestatic(String owner, String name, String desc) {
        return u1(0xB8).u2(cp.methodRef(owner, name, desc));
    }
    public CodeBuilder invokestaticInterface(String owner, String name, String desc) {
        return u1(0xB8).u2(cp.interfaceMethodRef(owner, name, desc));
    }
    public CodeBuilder invokeinterface(String owner, String name, String desc, int count) {
        return u1(0xB9).u2(cp.interfaceMethodRef(owner, name, desc)).u1(count).u1(0);
    }
    public CodeBuilder invokedynamic(int indyCpIndex) {
        return u1(0xBA).u2(indyCpIndex).u2(0);
    }

    // Objects & Arrays
    public CodeBuilder newObject(String internalName) {
        return u1(0xBB).u2(cp.classInfo(internalName));
    }
    public CodeBuilder newarray(int atype) { return u1(0xBC).u1(atype); }
    public CodeBuilder anewarray(String internalName) {
        return u1(0xBD).u2(cp.classInfo(internalName));
    }
    public CodeBuilder arraylength() { return u1(0xBE); }
    public CodeBuilder athrow() { return u1(0xBF); }
    public CodeBuilder checkcast(String internalName) {
        return u1(0xC0).u2(cp.classInfo(internalName));
    }
    public CodeBuilder instanceOf(String internalName) {
        return u1(0xC1).u2(cp.classInfo(internalName));
    }
    public CodeBuilder monitorenter() { return u1(0xC2); }
    public CodeBuilder monitorexit() { return u1(0xC3); }
    public CodeBuilder multianewarray(String descriptor, int dimensions) {
        return u1(0xC5).u2(cp.classInfo(descriptor)).u1(dimensions);
    }
    public CodeBuilder ifnull(Label target) { return branch(0xC6, target); }
    public CodeBuilder ifnonnull(Label target) { return branch(0xC7, target); }
    public CodeBuilder gotoW(Label target) { return branchWide(0xC8, target); }
    public CodeBuilder jsrW(Label target) { return branchWide(0xC9, target); }

    byte[] toAttributeBytes() {
        byte[] rawCode = code.toByteArray();
        for (Patch p : patches) {
            if (p.target.position < 0) {
                throw new IllegalStateException("Unbound label in CodeBuilder");
            }
            int offset = p.target.position - p.opcodePos;
            if (p.wide) {
                rawCode[p.operandPos] = (byte) ((offset >>> 24) & 0xFF);
                rawCode[p.operandPos + 1] = (byte) ((offset >>> 16) & 0xFF);
                rawCode[p.operandPos + 2] = (byte) ((offset >>> 8) & 0xFF);
                rawCode[p.operandPos + 3] = (byte) (offset & 0xFF);
            } else {
                rawCode[p.operandPos] = (byte) ((offset >>> 8) & 0xFF);
                rawCode[p.operandPos + 1] = (byte) (offset & 0xFF);
            }
        }

        ByteArrayOutputStream baos = new ByteArrayOutputStream(rawCode.length + 32);
        DataOutputStream out = new DataOutputStream(baos);
        try {
            out.writeShort(maxStack);
            out.writeShort(maxLocals);
            out.writeInt(rawCode.length);
            out.write(rawCode);
            out.writeShort(exceptions.size());
            for (ExceptionEntry ex : exceptions) {
                if (ex.start.position < 0 || ex.end.position < 0 || ex.handler.position < 0) {
                    throw new IllegalStateException("Unbound exception label");
                }
                out.writeShort(ex.start.position);
                out.writeShort(ex.end.position);
                out.writeShort(ex.handler.position);
                out.writeShort(ex.catchTypeIndex);
            }
            List<ClassBuilder.Attribute> allCodeAttrs = new ArrayList<>(codeAttributes);
            if (!sameFrameLabels.isEmpty()) {
                int[] pcs = new int[sameFrameLabels.size()];
                for (int i = 0; i < pcs.length; i++) {
                    int p = sameFrameLabels.get(i).position;
                    if (p < 0) throw new IllegalStateException("Unbound stackmap label");
                    pcs[i] = p;
                }
                java.util.Arrays.sort(pcs);
                ByteArrayOutputStream smt = new ByteArrayOutputStream();
                int count = 0;
                int prev = -1;
                for (int pc : pcs) {
                    if (pc != prev) { count++; prev = pc; }
                }
                ClassBuilder.writeU2(smt, count);
                prev = -1;
                boolean first = true;
                for (int pc : pcs) {
                    if (pc == prev) continue;
                    int delta = first ? pc : (pc - prev - 1);
                    if (delta <= 63) {
                        smt.write(delta); // same_frame
                    } else {
                        smt.write(251); // same_frame_extended
                        ClassBuilder.writeU2(smt, delta);
                    }
                    prev = pc;
                    first = false;
                }
                allCodeAttrs.add(new ClassBuilder.Attribute(cp.utf8("StackMapTable"), smt.toByteArray()));
            }
            out.writeShort(allCodeAttrs.size());
            for (ClassBuilder.Attribute attr : allCodeAttrs) {
                out.writeShort(attr.nameIndex);
                out.writeInt(attr.info.length);
                out.write(attr.info);
            }
            out.flush();
            return baos.toByteArray();
        } catch (IOException e) {
            throw new AssertionError(e);
        }
    }
}
