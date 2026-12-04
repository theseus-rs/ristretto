package org.theseus.ristretto.springboot;

public record TaskRecord(long id, String title, boolean completed) {
    public record Input(String title, boolean completed) {}
}
