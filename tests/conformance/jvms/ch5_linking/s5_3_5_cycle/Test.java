import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        MemoryLoader superCycle = new MemoryLoader();
        superCycle.put("CycleA", ClassBuilder.of("CycleA").superClass("CycleB").build());
        superCycle.put("CycleB", ClassBuilder.of("CycleB").superClass("CycleA").build());
        try {
            Class.forName("CycleA", false, superCycle);
            throw new AssertionError("superclass cycle succeeded");
        } catch (ClassCircularityError expected) {}

        MemoryLoader ifaceCycle = new MemoryLoader();
        int iflags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_INTERFACE | ClassBuilder.ACC_ABSTRACT;
        ifaceCycle.put("IfaceA", ClassBuilder.of("IfaceA").access(iflags).addInterface("IfaceB").build());
        ifaceCycle.put("IfaceB", ClassBuilder.of("IfaceB").access(iflags).addInterface("IfaceA").build());
        try {
            Class.forName("IfaceA", false, ifaceCycle);
            throw new AssertionError("superinterface cycle succeeded");
        } catch (ClassCircularityError expected) {}
        System.out.println("JVMS.5.3.5.CYCLE passed");
    }
}
