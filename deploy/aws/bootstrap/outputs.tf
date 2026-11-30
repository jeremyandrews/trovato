output "state_tfvars" {
  description = "Written to deploy/aws/state.tfvars (README, step 2)."
  value       = <<-EOT
    state_bucket      = "${aws_s3_bucket.state.id}"
    state_region      = "${var.region}"
    state_kms_key_arn = "${aws_kms_key.state.arn}"
  EOT
}
