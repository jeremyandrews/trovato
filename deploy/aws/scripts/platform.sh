#!/usr/bin/env bash
# Once per cluster, after the environment's first apply (README, step 8):
# kubectl access, the node class and pool, the load balancer class, network
# policy, External Secrets, and the database administration namespace.
#
#   deploy/aws/scripts/platform.sh
#
# Safe to run again. Needs tofu, aws, kubectl, helm and curl.
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
need tofu aws kubectl helm jq curl awk

json="$(install_json)"
CLUSTER="$(jq -r .cluster_name <<<"$json")"
export CLUSTER
NODE_ROLE="$(jq -r .node_role_name <<<"$json")"
export NODE_ROLE
AWS_REGION="$(jq -r .region <<<"$json")"
export AWS_REGION
DBA_READER_ROLE="$(jq -r .dba_reader_role_arn <<<"$json")"
export DBA_READER_ROLE
DB_MASTER_SECRET_ARN="$(jq -r .database_master_secret_arn <<<"$json")"
export DB_MASTER_SECRET_ARN

aws eks update-kubeconfig --name "$CLUSTER" --region "$AWS_REGION" --alias "$CLUSTER"

platform="$AWS_DIR/kubernetes/platform"
render "$platform/nodeclass.yaml" | kubectl apply -f -
kubectl apply -f "$platform/nodepool.yaml" -f "$platform/ingressclass.yaml"

helm upgrade --install external-secrets external-secrets \
    --repo https://charts.external-secrets.io --version 2.15.0 \
    --namespace external-secrets --create-namespace \
    --values "$platform/external-secrets-values.yaml" --wait

render "$AWS_DIR/kubernetes/dba/00-dba.yaml" | kubectl apply -f -
kubectl -n trovato-dba create configmap create-site-sql \
    --from-file=create-site.sql="$AWS_DIR/kubernetes/dba/create-site.sql" \
    --dry-run=client -o yaml | kubectl apply -f -
rds_ca_configmap trovato-dba
echo "platform ready on $CLUSTER"
