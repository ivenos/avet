# Docker

avet runs as the image `ivenos/avet` from [Docker Hub](https://hub.docker.com/r/ivenos/avet) or `ghcr.io/ivenos/avet`, for amd64 and arm64.

## Compose

```yaml
services:
  avet:
    image: ivenos/avet:dev
    user: "1000:1000"
    volumes:
      - ./input:/input
      - ./output:/output
    restart: unless-stopped
```

- The image needs Docker 23 or newer.
- `dev` is rebuilt with every commit to `main`, so expect bugs and breaking changes. Until the first release it's the only tag.
- Create `input/` and `output/` before the first start, owned by `user`. Docker creates missing ones owned by root.
- On a host with SELinux, such as Fedora or openSUSE, add `security_opt: [label=disable]`.
- `[target_quality]` needs a GPU, and scene detection is faster with one. For Intel or AMD, add `devices: ["/dev/dri:/dev/dri"]` and `group_add` with the ID of the host's `render` group (`getent group render`).
- For an NVIDIA GPU, install the [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html) and add `gpus: all`.
- For notifications, run [Apprise API](https://github.com/caronc/apprise-api) as `caronc/apprise` beside avet, store the services under the key `avet` and set `NOTIFY_URL: http://apprise:8000/notify/avet`.
- [Environment variables](environment-variables.md#docker) go under `environment`.
- `docker compose pull && docker compose up -d` switches to the newest build.
- `docker compose stop` ends avet after 10 s, or after `stop_grace_period`.

## Commands

```bash
docker compose up -d                                                                                # starts avet
docker compose logs -f avet                                                                         # follows the log
docker compose exec avet status                                                                     # shows the status view
docker compose run --rm avet --once                                                                 # encodes all videos, then ends
docker compose run --rm avet retitle --profile /input/movies "/output/The Movie (2021).mkv"          # lists the new titles
docker compose run --rm avet retitle --profile /input/movies --apply "/output/The Movie (2021).mkv"  # writes them
```

- `status` works with `docker compose exec`, not with `docker compose run`.
- `--once` ends with exit code 1 if `input` still holds videos.
- `--once` waits while another avet uses the same folders. `docker compose stop` ends that one.

## Licenses

The image ships the same software as the AppImage, each under its own license. The license texts are in `/usr/share/licenses/` and `/usr/share/doc/`.
