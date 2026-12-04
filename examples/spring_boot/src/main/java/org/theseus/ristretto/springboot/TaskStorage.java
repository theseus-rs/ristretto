package org.theseus.ristretto.springboot;

import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.List;
import java.util.Optional;
import org.springframework.jdbc.core.simple.JdbcClient;
import org.springframework.stereotype.Component;

@Component
public class TaskStorage {
    private final JdbcClient db;

    public TaskStorage(JdbcClient db) {
        this.db = db;
    }

    private static TaskRecord mapRow(ResultSet rs, int index) throws SQLException {
        return new TaskRecord(
                rs.getLong("id"),
                rs.getString("title"),
                rs.getBoolean("completed"));
    }

    public String postgresVersion() {
        return db.sql("SELECT version()").query(String.class).single();
    }

    public List<TaskRecord> listAll() {
        return db.sql("SELECT id, title, completed FROM tasks ORDER BY id")
                .query(TaskStorage::mapRow)
                .list();
    }

    public Optional<TaskRecord> fetchOne(long id) {
        return db.sql("SELECT id, title, completed FROM tasks WHERE id = :id")
                .param("id", id)
                .query(TaskStorage::mapRow)
                .optional();
    }

    public TaskRecord insert(String title, boolean completed) {
        return db.sql(
                        "INSERT INTO tasks (title, completed) "
                                + "VALUES (:title, :completed) "
                                + "RETURNING id, title, completed")
                .param("title", title)
                .param("completed", completed)
                .query(TaskStorage::mapRow)
                .single();
    }

    public Optional<TaskRecord> replace(long id, String title, boolean completed) {
        return db.sql(
                        "UPDATE tasks SET title = :title, completed = :completed "
                                + "WHERE id = :id "
                                + "RETURNING id, title, completed")
                .param("id", id)
                .param("title", title)
                .param("completed", completed)
                .query(TaskStorage::mapRow)
                .optional();
    }

    public boolean remove(long id) {
        return db.sql("DELETE FROM tasks WHERE id = :id").param("id", id).update() > 0;
    }
}
