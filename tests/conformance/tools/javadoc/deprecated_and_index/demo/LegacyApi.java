package demo;

/**
 * Legacy API exercising @deprecated, @param, @return, and @throws tags.
 */
public class LegacyApi {
    /**
     * Computes a legacy value.
     *
     * @param input non-negative input
     * @return doubled value
     * @throws IllegalArgumentException if input is negative
     * @deprecated Use {@link #modernCompute(int)} instead.
     */
    @Deprecated
    public int oldCompute(int input) {
        if (input < 0) {
            throw new IllegalArgumentException("negative");
        }
        return input * 2;
    }

    /**
     * Modern replacement method.
     *
     * @param input integer value
     * @return incremented value
     */
    public int modernCompute(int input) {
        return input + 1;
    }
}
