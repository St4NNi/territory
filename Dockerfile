# Stage 1: Build the Rust application
FROM rust:1.91-alpine AS builder

# Install build dependencies for musl
RUN apk add --no-cache \
    musl-dev \
    pkgconfig \
    openssl-dev \
    openssl-libs-static

# Create a new empty shell project
WORKDIR /app

# Copy manifests
COPY Cargo.toml Cargo.lock* ./

# Copy source code
COPY . .

# Build for release with musl target
RUN cargo build --release --target x86_64-unknown-linux-musl

# Stage 2: Runtime image
FROM alpine:latest

# Install runtime dependencies
RUN apk add --no-cache ca-certificates

WORKDIR /app

# Copy the binary from builder
COPY --from=builder /app/target/x86_64-unknown-linux-musl/release/territory_server .

# Expose the port (adjust if your app uses a different port)
EXPOSE 8080
EXPOSE 3000

# Run the binary
CMD ["./territory_server"]
