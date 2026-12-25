output "name" {
  value = aws_eks_cluster.this.name
}

output "endpoint" {
  value = aws_eks_cluster.this.endpoint
}

output "cluster_security_group_id" {
  description = "The security group Auto Mode gives every node and the control plane."
  value       = aws_eks_cluster.this.vpc_config[0].cluster_security_group_id
}

output "node_role_name" {
  value = aws_iam_role.node.name
}

output "pod_identity_trust_policy" {
  description = "Trust policy for a role that pods assume through EKS Pod Identity."
  value       = local.pod_identity_trust
}

output "arn" {
  value = aws_eks_cluster.this.arn
}
