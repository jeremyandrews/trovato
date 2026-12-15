output "smtp_user_name" {
  value = aws_iam_user.smtp.name
}

# SES signs with a zone of its region (dkim.<region>.amazonses.com), which
# get-email-identity reports as SigningHostedZone and the provider does not
# expose. The global dkim.amazonses.com holds no key for an identity in a
# region such as eu-south-1, so a record pointing there leaves DKIM PENDING.
data "aws_region" "current" {}

output "dkim_records" {
  description = "Add each as a DNS-only CNAME in Cloudflare."
  value = flatten([for d, identity in aws_sesv2_email_identity.domain : [
    for t in identity.dkim_signing_attributes[0].tokens : {
      name  = "${t}._domainkey.${d}"
      type  = "CNAME"
      value = "${t}.dkim.${data.aws_region.current.region}.amazonses.com"
    }
  ]])
}
