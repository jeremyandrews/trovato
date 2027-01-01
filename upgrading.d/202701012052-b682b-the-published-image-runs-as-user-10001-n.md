## The image runs as user 10001, and compose keeps its databases to this machine

**Who this affects:** installs that run the published image as root with a volume, images
built on it, and users of `docker-compose.yml`. Until a volume is handed over, the new
server refuses to start and prints the command.

**Docker,** with the servers stopped, for each volume and the directory it is mounted on:

```sh
docker run --rm --user 0:0 --entrypoint chown -v VOLUME:/app/uploads \
  ghcr.io/jeremyandrews/trovato:TAG -R 10001:10001 /app/uploads
```

**Compose:**

```sh
docker compose stop SERVICE
docker compose run --rm --no-deps --user 0:0 --entrypoint chown SERVICE -R 10001:10001 /app/uploads
docker compose up -d SERVICE
```

**Kubernetes,** for a volume whose driver ignores `fsGroup`, then the new `deployment.yaml`:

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

**With servers running,** where the release allows it, [in this
order](docs/deployment/container-user.md#with-servers-running):

```sh
# 1. Restart every old server with this command.
sh -c 'umask 002; exec ./trovato'
# 2. As root, on the shared volume. It has to succeed.
find /shared -type d -exec chown 10001:10001 {} + -exec chmod g+rwxs {} +
# 3. Roll out the new release. 4. When the last old server is gone, as root:
chown -R 10001:10001 /shared
```

**An image built on Trovato's** that installs something:

```dockerfile
USER root
# your own RUN steps
USER 10001:10001
```

**A file mounted for a command to read,** such as one for `trovato import`:

```sh
chmod a+r FILE
```

**`docker-compose.yml`** publishes PostgreSQL and Redis on `127.0.0.1` only, and its `full`
profile runs the newest release. In `.env`, to open a port to your network (after setting a
password of your own), and to keep a database a nightly build has migrated:

```sh
POSTGRES_BIND=0.0.0.0
REDIS_BIND=0.0.0.0
TROVATO_TAG=nightly
```
