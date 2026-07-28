# hft-hunter static infrastructure baseline.
#
# One-time resources only (VPC, subnet, security group, IAM instance
# profile, key pair). Probe instance lifecycles (launch / terminate /
# keep-kill) are managed programmatically by the Rust `cloud` crate.

terraform {
  required_version = ">= 1.5"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 5.0"
    }
  }
}

provider "aws" {
  region = var.region
}

# ---------------------------------------------------------------------------
# Network: one VPC + one public subnet in the hunting AZ.
# ---------------------------------------------------------------------------

resource "aws_vpc" "hunter" {
  cidr_block           = var.vpc_cidr
  enable_dns_support   = true
  enable_dns_hostnames = true

  tags = { Name = "hft-hunter" }
}

resource "aws_internet_gateway" "hunter" {
  vpc_id = aws_vpc.hunter.id

  tags = { Name = "hft-hunter" }
}

resource "aws_subnet" "probe" {
  vpc_id                  = aws_vpc.hunter.id
  cidr_block              = var.subnet_cidr
  availability_zone       = var.availability_zone
  map_public_ip_on_launch = true

  tags = { Name = "hft-hunter-probe" }
}

resource "aws_route_table" "public" {
  vpc_id = aws_vpc.hunter.id

  route {
    cidr_block = "0.0.0.0/0"
    gateway_id = aws_internet_gateway.hunter.id
  }

  tags = { Name = "hft-hunter-public" }
}

resource "aws_route_table_association" "probe" {
  subnet_id      = aws_subnet.probe.id
  route_table_id = aws_route_table.public.id
}

# ---------------------------------------------------------------------------
# Security group: SSH from the operator, collector port inside the VPC,
# all egress (probes reach exchanges over the internet).
# ---------------------------------------------------------------------------

resource "aws_security_group" "probe" {
  name        = "hft-hunter-probe"
  description = "hft-hunter probe instances"
  vpc_id      = aws_vpc.hunter.id

  ingress {
    description = "SSH from operator"
    from_port   = 22
    to_port     = 22
    protocol    = "tcp"
    cidr_blocks = [var.operator_cidr]
  }

  ingress {
    description = "Collector uploads inside the VPC"
    from_port   = var.collector_port
    to_port     = var.collector_port
    protocol    = "tcp"
    cidr_blocks = [var.vpc_cidr]
  }

  ingress {
    description = "Intra-fleet probe traffic (mock exchange, UDP echo)"
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    self        = true
  }

  egress {
    description = "All egress"
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }

  tags = { Name = "hft-hunter-probe" }
}

# ---------------------------------------------------------------------------
# IAM: instance profile with SSM access for keyless operations.
# ---------------------------------------------------------------------------

resource "aws_iam_role" "probe" {
  name = "hft-hunter-probe"

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Action    = "sts:AssumeRole"
      Effect    = "Allow"
      Principal = { Service = "ec2.amazonaws.com" }
    }]
  })
}

resource "aws_iam_role_policy_attachment" "ssm" {
  role       = aws_iam_role.probe.name
  policy_arn = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
}

resource "aws_iam_instance_profile" "probe" {
  name = "hft-hunter-probe"
  role = aws_iam_role.probe.name
}
