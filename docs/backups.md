# Backups and generated files

Generated files and `replace-song` use a local per-target lock. An unchanged write creates no backup. A changed existing file is backed up before replacement, with a UTC timestamp and a collision-safe sequence; a new file has no backup. Replacement is staged beside the target and renamed into place. Backups are retained even if a later commit fails. Keep backups on storage appropriate for their contents.

By default, backups are placed beside the target as `<filename>.<UTC timestamp>.<sequence>.bak`. Set `SCENECHIME_BACKUP_DIR` to an existing directory to store them elsewhere. External backup filenames additionally contain a target-path identifier. Set the same directory when listing or restoring. Moving a target changes its identifier for external backups.

```
scenechime backups list project.yaml
scenechime backups restore project.yaml /path/to/backup.bak
scenechime backups restore project.yaml /path/to/backup.bak --apply
```

Restore is a dry run unless `--apply` is passed. Applying a restore also backs up the current target; the selected backup remains intact. Only backups recognized for the target in its configured backup directory can be restored. Do not edit the persistent `.scenechime.lock` files while commands are running. Locks coordinate SceneChime processes, not unrelated editors, and a dry run is a point-in-time preview.

The engine refuses common sensitive filenames and recognizable secret assignments or private-key headers in both existing and proposed contents. This is a conservative heuristic, not a secret scanner: it cannot detect every secret, including arbitrary tokens, encoded credentials, or binary secrets. Do not use this feature on sensitive material. Backup file access depends on filesystem permissions and platform behavior.
