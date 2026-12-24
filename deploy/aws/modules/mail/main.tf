# SES sending (decision 6, ruling 5). Trovato sends over SMTP, and SES takes
# SMTP only with a password derived from an IAM user's access key, so this
# is the platform's one long lived key. It is held down:
#
# - the user has no console password and one policy: ses:SendRawEmail from
#   the sites' verified identities, only from the NAT gateway's address, and
#   an explicit deny of everything else, so a leaked password sends from the
#   cluster's own network or not at all;
# - the key is never made by tofu (it would be in state): init-secrets.sh
#   makes it and rotation replaces it (README, Rotating the SMTP key, every
#   90 days);
# - CloudTrail does not record SMTP sends, but any use of the key against an
#   AWS API is recorded and pages (modules/alerts, smtp-key-used-on-an-api),
#   and a send attempt from anywhere but the NAT address is refused by the
#   policy before SES accepts it.


resource "aws_sesv2_email_identity" "domain" {
  for_each               = toset(var.sending_domains)
  email_identity         = each.value
  configuration_set_name = aws_sesv2_configuration_set.this.configuration_set_name
}

resource "aws_sesv2_configuration_set" "this" {
  configuration_set_name = var.name
  delivery_options {
    tls_policy = "REQUIRE"
  }
  reputation_options {
    reputation_metrics_enabled = true
  }
  sending_options {
    sending_enabled = true
  }
}

# Accepted: SES SMTP authenticates as an IAM user only, so the policy is on
# the user; there is no role to put it on (decision 6).
#trivy:ignore:AVD-AWS-0143
resource "aws_iam_user" "smtp" {
  name = var.smtp_user_name
  path = "/trovato/"
  # Its access key is made outside tofu (init-secrets.sh), and AWS refuses to
  # delete a user that has one: turning ses_enabled off deletes it first.
  force_destroy = true
}

resource "aws_iam_user_policy" "smtp" {
  name = "send-from-the-cluster-only"
  user = aws_iam_user.smtp.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid    = "SendFromTheNat"
        Effect = "Allow"
        Action = "ses:SendRawEmail"
        # A send is authorized against the identity and against the
        # configuration set it goes through (each identity's default, above):
        # both are resource types of ses:SendRawEmail
        # (https://docs.aws.amazon.com/service-authorization/latest/reference/list_amazonses.html).
        Resource = concat([for d in aws_sesv2_email_identity.domain : d.arn], [aws_sesv2_configuration_set.this.arn])
        Condition = {
          IpAddress = { "aws:SourceIp" = ["${var.nat_public_ip}/32"] }
        }
      },
      {
        Sid       = "NothingElse"
        Effect    = "Deny"
        NotAction = "ses:SendRawEmail"
        Resource  = "*"
      },
      {
        Sid      = "NowhereElse"
        Effect   = "Deny"
        Action   = "ses:SendRawEmail"
        Resource = "*"
        Condition = {
          NotIpAddress = { "aws:SourceIp" = ["${var.nat_public_ip}/32"] }
        }
      },
    ]
  })
}
