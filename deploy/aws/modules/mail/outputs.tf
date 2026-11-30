output "smtp_user_name" {
  value = aws_iam_user.smtp.name
}

output "dkim_records" {
  description = "Add each as a DNS-only CNAME in Cloudflare."
  value = flatten([for d, identity in aws_sesv2_email_identity.domain : [
    for t in identity.dkim_signing_attributes[0].tokens : {
      name  = "${t}._domainkey.${d}"
      type  = "CNAME"
      value = "${t}.dkim.amazonses.com"
    }
  ]])
}
