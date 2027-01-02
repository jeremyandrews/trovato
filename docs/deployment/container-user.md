# The user the container runs as

The published image, `ghcr.io/jeremyandrews/trovato`, runs the server and every
`trovato` command as user 10001, group 10001. That user has no password, no login
shell and no home directory. Releases up to 0.107.0 ran as root, so a volume one of
them wrote has to be [handed over](#handing-over-a-volume) once.

## What it may write

| Path | What is written there | Moved by |
|---|---|---|
| `/app/uploads` | Uploaded files, and their resized copies under `styles/` | `UPLOADS_DIR`, `DATA_DIR`; nothing with `FILE_STORAGE=s3` |
| `/app/static/pagefind` | The search index | `PAGEFIND_OUTPUT_DIR`, `DATA_DIR`, or the first `STATIC_DIR` |
| `/app/static/.pagefind_build_<id>` | The next search index while it is built, beside the one above | follows the index |
| `/app/config` | `trovato config export`, when it is given no directory | its argument |
| `/tmp` | Parts of an account's data archive while it is made | `TMPDIR` |
| `/data`, `/shared` | Nothing by default: for the volume `DATA_DIR` or `UPLOADS_DIR` points to | |

Everything else in the image belongs to root and can only be read: the program,
`plugins/`, `templates/`, `themes/` and the shipped files of `static/`. `trovato
plugin install` writes nothing there. It copies a module only where a build left one
(`target/` beside the plugin directory), and the image has none. Put a plugin of your
own in another directory and list it in `PLUGINS_DIR`. It only has to be readable.

A command that writes a file you name (`trovato export`, `trovato config export`)
needs a directory this user can write, for example one in `/tmp`.

A file you mount or `docker cp` into the container for a command to read (`trovato
import`) has to be readable by this user, and so does its directory. Run
`chmod a+r FILE`, or for a file that has to stay private `chown 10001 FILE`.

## A new volume

Docker gives a new named volume the owner of the directory it is mounted on. So
a volume on `/app/uploads`, `/app/static/pagefind`, `/data`, `/data/uploads` or
`/shared` needs nothing. On any other path, and for a directory of the host
(`-v /srv/uploads:/app/uploads`), hand it over once as below.

On Kubernetes, `fsGroup: 10001` does it for a volume whose driver supports that
([deploy/kubernetes/](../../deploy/kubernetes/)). Most `ReadWriteMany` volumes, NFS
among them, do not: hand those over.

## Handing over a volume

A server whose uploads belong to another user refuses to start, names each directory
and prints the `chown` to run. So does a server with a
published search index, where that or the directory above it belongs to another user:
the next index is built there. To do it before you
upgrade, stop the servers and run one of these. Give it the directory the volume is
mounted on, and the tag of the new release for `TAG`.

Docker:

```sh
docker run --rm --user 0:0 --entrypoint chown -v VOLUME:/app/uploads \
  ghcr.io/jeremyandrews/trovato:TAG -R 10001:10001 /app/uploads
```

Compose, with the service's name for `SERVICE`:

```sh
docker compose stop SERVICE
docker compose run --rm --no-deps --user 0:0 --entrypoint chown SERVICE \
  -R 10001:10001 /app/uploads
docker compose up -d SERVICE
```

Kubernetes, for the example manifests and their claim `trovato-shared`:

```sh
kubectl scale deployment/trovato --replicas=0
kubectl wait --for=delete pod -l app.kubernetes.io/name=trovato,app.kubernetes.io/component=server --timeout=5m
kubectl apply -f - <<'YAML'
apiVersion: batch/v1
kind: Job
metadata:
  name: trovato-volume-owner
spec:
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: chown
          image: ghcr.io/jeremyandrews/trovato:TAG
          command: ["chown", "-R", "10001:10001", "/shared"]
          securityContext:
            runAsUser: 0
          volumeMounts:
            - name: shared
              mountPath: /shared
      volumes:
        - name: shared
          persistentVolumeClaim:
            claimName: trovato-shared
YAML
kubectl wait --for=condition=complete --timeout=30m job/trovato-volume-owner
kubectl delete job/trovato-volume-owner
```

Then go on with the upgrade ([upgrades.md](upgrades.md)), with the new
`deployment.yaml`. An NFS server that maps root to nobody refuses the `chown`: run it
on the NFS server.

**Going back** to a release that ran as root needs nothing: root reads, changes
and deletes every file. Run the `chown` again before the next upgrade.

## With servers running

Only for a release that may be rolled out with servers running
([upgrades.md](upgrades.md)). While an old server, running as root, and a new one
share a volume, the old one goes on making directories the new one cannot write in: a
new month of uploads, a new image style. One `chown` cannot reach those. So first
make the old servers leave what they write open to the group, and the directories
pass their group on:

1. Restart each old server, one at a time, with the command `sh -c 'umask 002; exec
   ./trovato'` and nothing else changed. In compose that is `command: ["sh", "-c",
   "umask 002; exec ./trovato"]`. On Kubernetes:

   ```sh
   kubectl patch deployment/trovato --type=json -p '[{"op": "add",
     "path": "/spec/template/spec/containers/0/command",
     "value": ["sh", "-c", "umask 002; exec ./trovato"]}]'
   kubectl rollout status deployment/trovato
   ```

2. When all of them have restarted, and while they serve, run this as root on the
   shared volume, in the way of the section above:

   ```sh
   find /shared -type d -exec chown 10001:10001 {} + -exec chmod g+rwxs {} +
   ```

   On Kubernetes that is the same Job, without the `kubectl scale`, and with this
   command:

   ```yaml
   command: ["find", "/shared", "-type", "d", "-exec", "chown", "10001:10001", "{}", "+",
             "-exec", "chmod", "g+rwxs", "{}", "+"]
   ```

   It has to succeed (`kubectl logs job/trovato-volume-owner` says why it did not).
   Run it again when it names a directory that was deleted meanwhile, as the search
   index's build directories are. Go on only when it reported nothing.

3. Roll out the new release, one server at a time. Old and new servers now read,
   change and delete each other's files, the search index included.
4. When the last old server is gone, and you will not go back, run
   `chown -R 10001:10001 /shared` the same way.

**Rolling back** in the middle, or after step 3, is the ordinary rollback to the
servers of step 1. Keep their `umask 002` until step 4, and nothing has to be handed
over again.

## An image built on this one

`USER` is inherited, so a step that installs a package or writes outside the
directories above now fails with "Permission denied". Put your steps between two
lines:

```dockerfile
FROM ghcr.io/jeremyandrews/trovato:TAG
USER root
RUN apt-get update && apt-get install -y --no-install-recommends jq
USER 10001:10001
```

`COPY` needs neither line: it writes as root, and the server only has to read the
files. Use `COPY --chown=10001:10001` for a directory the server writes.
