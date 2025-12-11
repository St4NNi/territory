# 🏴 Territory

> *"In a world where pixels are power, only the most ruthless will survive."*

A chaotic multiplayer territory conquest game where players battle to **DOMINATE THE ENTIRE ARENA**. Draw your trails, capture land, and eliminate enemies by running into their exposed trails. Last one standing wins... or be the first to claim 100% of the map! 🎮

⚠️ **Disclaimer**: This is a toy project created primarily to test AI coding capabilities (built with assistance from GitHub Copilot / Claude Sonnet / Opus 4.5) with manual curation. Expect bugs, balance issues, and the occasional server meltdown. But hey, that's part of the fun, right? 

## ✨ Features

- **🌐 Real-time multiplayer** - Compete against other players in real-time chaos
- **🗺️ Territory capture** - Expand your empire by drawing trails and enclosing areas
- **🚀 Boost mechanic** - Go FAST! (but it costs you territory... worth it?)
- **🧱 Wall placement** - Build defensive walls to trap your enemies
- **📱 Mobile support** - Conquer on the go with touch controls

## 🔧 Requirements

- Rust 1.88+ (for building from source)
- Docker (for containerized deployment)
- Kubernetes (for when you want to go full enterprise mode 😎)

## 🚀 Running Locally

### From Source

```bash
# Build and run
cargo run --release

# The game will be available at:
# - HTTP Server: http://localhost:3000
# - WebSocket: ws://localhost:8080
```

### With Docker

```bash
# Build the Docker image
docker build -t territory-game .

# Run the container
docker run -p 3000:3000 -p 8080:8080 territory-game
```

Open your browser to `http://localhost:3000` to play.

## ☸️ Deployment

### Kubernetes

Deploy to a Kubernetes cluster with NGINX Ingress:

```bash
kubectl apply -f k8s-deployment.yaml
```

The deployment includes:
- NGINX Ingress with WebSocket support
- TLS configuration (update the secret name for your certificate)

Update the hostname in `k8s-deployment.yaml` to match your domain.

## 🎮 How to Play

1. Enter your warrior name and smash that "Start" button
2. **🖱️ Move**: Mouse (desktop) or touch (mobile) to control direction
3. **⚡ Boost**: Left-click or Space (desktop) / Boost button (mobile) - *burns territory for speed*
4. **🧱 Place Wall**: Right-click (desktop) / Wall button (mobile) - *uses wall budget*
5. **🏴 Capture Territory**: Leave your territory, draw a trail, and return to claim the enclosed area
6. **🏆 Win**: Capture **100% of the arena** to achieve TOTAL DOMINATION!

### 💡 Pro Tips

- ☠️ Hitting your own trail = instant death. Don't be that person.
- 🎯 Run into OTHER players' trails to eliminate them and steal their glory!
- 🚀 Boost drains your territory - use it to escape... or to chase down prey
- 🧱 Walls can trap enemies but cost precious wall budget
- 📈 Bigger captures = more wall budget = more chaos potential

## ⚙️ Architecture

*For the nerds among us:*

- **Backend**: Rust with Tokio async runtime (blazingly fast™)
  - WebSocket server on port 8080 for game state
  - HTTP server on port 3000 for static files
- **Frontend**: Vanilla JavaScript with PixiJS v8 for buttery smooth rendering
- **Protocol**: JSON over WebSocket with delta compression (fancy!)

## 📁 Project Structure

```
territory/
├── src/
│   └── main.rs          # Rust game server
├── index.html           # Game HTML/CSS
├── game.js              # Game client logic
├── Cargo.toml           # Rust dependencies
├── Dockerfile           # Container build
└── k8s-deployment.yaml  # Kubernetes manifests
```

## 📜 License

MIT License - see [LICENSE](LICENSE) for details.

---

*Made with ☕, 🎵, and questionable life choices.*

*Now go forth and CONQUER!* 🏴
