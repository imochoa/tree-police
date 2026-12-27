# Query-case fixtures for the "security" category rules in
# queries/rules-tf.scm. See ../python/forbidden-patterns.py for the format.

resource "aws_security_group_rule" "open" {
  type              = "ingress"
  security_group_id = "sg-123"
  cidr_blocks       = ["0.0.0.0/0"]
  # <- @open_cidr_block
}

resource "aws_vpc_security_group_ingress_rule" "open" {
  security_group_id = "sg-123"
  cidr_ipv4         = "0.0.0.0/0"
  # <- @open_cidr_block
}

resource "aws_vpc_security_group_ingress_rule" "office" {
  security_group_id = "sg-123"
  cidr_ipv4         = "10.0.0.0/8"
}
