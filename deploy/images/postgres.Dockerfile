# syntax=docker/dockerfile:1.7
# Pyo's Postgres: CloudNativePG's `system` image for one major version
# (PG_MAJOR: 16, 17 or 18), pinned, plus the extensions its databases can
# turn on that the image doesn't have: pg_cron, pg_hint_plan, pg_partman and
# TimescaleDB (the Apache 2 build), from the PostgreSQL apt repository
# (PGDG) the base already uses. pgvector and pgaudit come with the base.
# Built with each release as postgres-<major>; pyo-db-controller runs the one
# for a database's version (PYO_DB_POSTGRES_IMAGE_<major>).
#
# `system`, not `standard`: the base keeps barman-cloud, which Postgres
# backups use (barmanObjectStore).
#
# apt-get upgrade takes Debian's security fixes newer than the base image,
# as pyo.Dockerfile's runtime does.

ARG PG_MAJOR=18
ARG BASE_16=ghcr.io/cloudnative-pg/postgresql:16-system-trixie@sha256:8be8ee518675b83ef82b3980a48a7f7815feac3ffd8941ad5675420f52a49db5
ARG BASE_17=ghcr.io/cloudnative-pg/postgresql:17-system-trixie@sha256:3ff66fa8a4f0debce875b8c5d58d6ce7c3218736a976f70d9dd658ffa81698cc
ARG BASE_18=ghcr.io/cloudnative-pg/postgresql:18-system-trixie@sha256:bd21f0fc02b23e32e05f17102d6facd6c55c5fcde38687b2c1ccbeebd306788f

FROM ${BASE_16} AS base-16
FROM ${BASE_17} AS base-17
FROM ${BASE_18} AS base-18

FROM base-${PG_MAJOR}
ARG PG_MAJOR
USER root
RUN apt-get update \
 && apt-get upgrade -y \
 && apt-get install -y --no-install-recommends \
      "postgresql-${PG_MAJOR}-cron" \
      "postgresql-${PG_MAJOR}-pg-hint-plan" \
      "postgresql-${PG_MAJOR}-partman" \
      "postgresql-${PG_MAJOR}-timescaledb" \
 && apt-get purge -y --auto-remove -o APT::AutoRemove::RecommendsImportant=false \
 && rm -rf /var/lib/apt/lists/* /var/cache/* /var/log/*
# CloudNativePG runs Postgres as uid 26.
USER 26
