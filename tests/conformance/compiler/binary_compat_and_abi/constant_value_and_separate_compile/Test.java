public class Test {
    public static void main(String[] args) {
        // JLS §13.1: reading compile-time constants must NOT trigger static initialization of Constants.
        int c = Constants.INLINE_CONST;
        String s = Constants.INLINE_STR;
        int before = Constants.INLINE_CONST; // still constant
        int runtime = Constants.RUNTIME_FINAL; // triggers <clinit>
        System.out.println("consts=" + c + ":" + s + ":" + before);
        System.out.println("runtime=" + runtime + " inits=" + Constants.initCount);
    }
}
