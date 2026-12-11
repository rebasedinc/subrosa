# Observe crates.io releases

The observer reads the crates.io daily dump and a local mirror of the crates.io index. It uses Python 3 and SQLite.
The Rust writer signs the exported entries. Developers who use `sr` only need the verifier configuration.

1. Record a full index commit before the dump starts. Keep its history in the local index mirror.
2. Load the dump. The observer joins the crate and version tables on disk.

   ```sh
   python3 registry/ingest.py history.sqlite backfill db-dump.tar.gz "$INDEX_BASE"
   ```

3. Update the local mirror. Follow an index commit with the operator's contact information.

   ```sh
   python3 registry/ingest.py history.sqlite follow "$INDEX_MIRROR" "$INDEX_HEAD" --user-agent "$CONTACT"
   ```

4. Export the observations to a new file. After export succeeds, give that file to the writer.

   ```sh
   python3 registry/ingest.py history.sqlite export > entries.new &&
     registry log "$LOG_DIR" "$ORIGIN" entries.new < "$SEED_FILE"
   ```

Use one observer database per origin. The follower waits at least one second between API requests.
A stopped follower resumes at its last completed index commit. A conflicting checksum stops ingestion and preserves the first value.

The signed `pub-v1` field contains the crates.io account ID or `-` when the account is unknown.
When available, it also contains the provider, repository, numeric run or job ID, and commit.
The database dump lacks build evidence. A legacy signed entry keeps its original bytes.

Keep signing and witness keys under separate custody. Distribute verifier keys through a channel independent of the log.
Back up the observer database and signed checkpoints. During recovery, verify the restored prefix against a checkpoint held by an independent witness.
