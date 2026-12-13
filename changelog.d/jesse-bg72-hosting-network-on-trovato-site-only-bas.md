The hosting network now runs on `trovato.site` alone: the network at the
apex, each blog at `<blog>.trovato.site`. The hosted Studio compose file, the
environment example, the AWS and Kubernetes notes, the network front page and
the design and deployment docs no longer point a blog, a certificate or a
visitor at `trovato.blog`, which stays a possible second base domain later.
A kernel test covers `BASE_DOMAIN` and `NETWORK_HOST` both set to one domain.
