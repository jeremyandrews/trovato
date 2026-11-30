output "cloudtrail_bucket" {
  value = aws_s3_bucket.logs["cloudtrail"].id
}

output "github_audit_bucket" {
  value = aws_s3_bucket.logs["github"].id
}

output "github_audit_role_arn" {
  description = "Paste into GitHub: Enterprise settings, Audit log, Log streaming, Amazon S3, OpenID Connect."
  value       = one(aws_iam_role.github_audit[*].arn)
}

output "trail_arn" {
  value = aws_cloudtrail.organization.arn
}
