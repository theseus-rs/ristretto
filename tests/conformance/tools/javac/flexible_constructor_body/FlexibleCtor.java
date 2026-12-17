public class FlexibleCtor {
    final int value;

    public FlexibleCtor(int value) {
        this.value = value;
    }

    public static class Child extends FlexibleCtor {
        public Child(int raw) {
            int normalized = raw < 0 ? 0 : raw;
            super(normalized);
        }
    }
}
