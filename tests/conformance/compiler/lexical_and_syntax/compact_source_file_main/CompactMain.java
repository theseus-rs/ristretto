void main() {
    var nums = List.of(2, 4, 6);
    int sum = 0;
    for (int n : nums) {
        sum += n;
    }
    IO.println("compact:" + sum);
}
