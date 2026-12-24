mock_provider "aws" {}

# The user's access keys are made outside tofu, and AWS deletes no user that
# has one unless tofu is told to delete them first.
run "turning_ses_off_deletes_the_user_with_its_keys" {
  command = plan
  module {
    source = "../mail"
  }
  variables {
    name            = "trovato"
    sending_domains = []
    nat_public_ip   = "192.0.2.20"
  }

  assert {
    condition     = aws_iam_user.smtp.force_destroy
    error_message = "the SMTP user could not be deleted while it has a key"
  }
}
