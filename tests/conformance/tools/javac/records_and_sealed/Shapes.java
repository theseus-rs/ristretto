public sealed interface Shapes permits Shapes.Circle, Shapes.Rect {
    record Circle(double radius) implements Shapes {
        public Circle {
            if (radius < 0) {
                throw new IllegalArgumentException("negative radius");
            }
        }
    }

    record Rect(double width, double height) implements Shapes {}
}
