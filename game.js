// Game configuration
const MAX_VIEWPORT_SIZE = 1200;
const MIN_VIEWPORT_SIZE = 600;
const PLAYER_SPEED = 5.0;
const PLAYER_BOOST_MULTIPLIER = 1.5;
const INTERP_DELAY = 80;
const MAX_EXTRAPOLATE = 150;

const COLORS = [0x00ffff, 0xff00ff, 0xffff00, 0x00ff00, 0xff6600, 0xff0066, 0x6600ff, 0x00ff99];
const COLOR_STRINGS = ['#00ffff', '#ff00ff', '#ffff00', '#00ff00', '#ff6600', '#ff0066', '#6600ff', '#00ff99'];

class StateBuffer {
    constructor() {
        this.states = [];
        this.maxStates = 6;
        this.visualAngle = null; // For extra smooth rotation
    }
    
    push(state) {
        this.states.push({
            timestamp: performance.now(),
            x: state.x,
            y: state.y,
            angle: state.angle,
            isBoosting: state.isBoosting || false
        });
        
        while (this.states.length > this.maxStates) {
            this.states.shift();
        }
    }
    
    getInterpolatedState(renderTime) {
        if (this.states.length === 0) return null;
        if (this.states.length === 1) {
            const s = this.states[0];
            if (this.visualAngle === null) this.visualAngle = s.angle;
            return { ...s, visualAngle: this.visualAngle };
        }
        
        let before = null;
        let after = null;
        
        for (let i = 0; i < this.states.length; i++) {
            if (this.states[i].timestamp <= renderTime) {
                before = this.states[i];
            } else {
                after = this.states[i];
                break;
            }
        }
        
        if (!before) {
            const s = this.states[0];
            if (this.visualAngle === null) this.visualAngle = s.angle;
            return { ...s, visualAngle: this.visualAngle };
        }
        
        if (!after) {
            if (this.states.length >= 2) {
                const s1 = this.states[this.states.length - 2];
                const s2 = this.states[this.states.length - 1];
                const dt = s2.timestamp - s1.timestamp;
                
                if (dt > 0) {
                    const extrapolateTime = renderTime - s2.timestamp;
                    if (extrapolateTime > MAX_EXTRAPOLATE) {
                        if (this.visualAngle === null) this.visualAngle = s2.angle;
                        this.visualAngle = this.lerpAngle(this.visualAngle, s2.angle, 0.15);
                        return { ...s2, visualAngle: this.visualAngle };
                    }
                    
                    const t = extrapolateTime / dt;
                    const extrapAngle = this.lerpAngle(s1.angle, s2.angle, 1 + t);
                    if (this.visualAngle === null) this.visualAngle = extrapAngle;
                    this.visualAngle = this.lerpAngle(this.visualAngle, extrapAngle, 0.15);
                    
                    return {
                        x: s2.x + (s2.x - s1.x) * t,
                        y: s2.y + (s2.y - s1.y) * t,
                        angle: extrapAngle,
                        visualAngle: this.visualAngle,
                        isBoosting: s2.isBoosting,
                        timestamp: renderTime
                    };
                }
            }
            const lastState = this.states[this.states.length - 1];
            if (this.visualAngle === null) this.visualAngle = lastState.angle;
            this.visualAngle = this.lerpAngle(this.visualAngle, lastState.angle, 0.15);
            return { ...lastState, visualAngle: this.visualAngle };
        }
        
        const dt = after.timestamp - before.timestamp;
        if (dt <= 0) return after;
        
        const t = (renderTime - before.timestamp) / dt;
        
        const interpAngle = this.lerpAngle(before.angle, after.angle, t);
        
        // Extra smooth the visual angle
        if (this.visualAngle === null) {
            this.visualAngle = interpAngle;
        } else {
            this.visualAngle = this.lerpAngle(this.visualAngle, interpAngle, 0.15);
        }
        
        return {
            x: before.x + (after.x - before.x) * t,
            y: before.y + (after.y - before.y) * t,
            angle: interpAngle,
            visualAngle: this.visualAngle,
            isBoosting: after.isBoosting,
            timestamp: renderTime
        };
    }
    
    lerpAngle(a, b, t) {
        let diff = b - a;
        while (diff > Math.PI) diff -= Math.PI * 2;
        while (diff < -Math.PI) diff += Math.PI * 2;
        return a + diff * t;
    }
}

class Game {
    constructor() {
        this.app = null;
        this.ws = null;
        this.playerId = null;
        this.playerName = '';
        this.players = new Map();
        this.worldRadius = 6000;
        this.wallPixelsPerPercent = 300;
        
        // PIXI containers
        this.worldContainer = null;
        this.territoriesContainer = null;
        this.wallsContainer = null;
        this.trailsContainer = null;
        this.playersContainer = null;
        this.particlesContainer = null;
        this.minimapContainer = null;
        
        // Graphics objects cache
        this.territoryGraphics = new Map();
        this.trailGraphics = new Map();
        this.wallGraphics = new Map();
        this.playerGraphics = new Map();
        this.playerNameTexts = new Map();
        
        // Particle pool
        this.particles = [];
        this.particlePool = [];
        this.maxParticles = 300;
        
        // State buffers
        this.stateBuffers = new Map();
        this.previousTerritories = new Map();
        
        // Input
        this.targetAngle = 0;
        this.isBoosting = false;
        this.isPlacingWall = false;
        this.touchId = null;
        
        // Camera
        this.cameraX = 0;
        this.cameraY = 0;
        this.targetCameraX = 0;
        this.targetCameraY = 0;
        this.cameraVelX = 0;
        this.cameraVelY = 0;
        this.viewportSize = MAX_VIEWPORT_SIZE;
        
        // Animation
        this.boostFlamePhase = 0;
        this.gameActive = false;
        this.lastTime = 0;
        
        // Mobile
        this.isMobile = 'ontouchstart' in window || navigator.maxTouchPoints > 0;
        
        this.init();
    }
    
    async init() {
        // Create PIXI Application (v8 syntax)
        this.app = new PIXI.Application();
        
        // Disable PIXI's internal WebGL support check to avoid "context lost" warnings
        // These warnings are from PIXI's feature detection and are harmless
        await this.app.init({
            background: 0x050510,
            resizeTo: window,
            antialias: true,
            resolution: Math.min(window.devicePixelRatio || 1, 2),
            autoDensity: true,
            preferWebGLVersion: 2,
            powerPreference: 'high-performance',
            hello: false, // Disable hello message
            skipExtensionImports: false
        });
        
        document.getElementById('gameContainer').appendChild(this.app.canvas);
        
        // Create containers
        this.worldContainer = new PIXI.Container();
        this.territoriesContainer = new PIXI.Container();
        this.wallsContainer = new PIXI.Container();
        this.trailsContainer = new PIXI.Container();
        this.playersContainer = new PIXI.Container();
        this.particlesContainer = new PIXI.Container();
        this.minimapContainer = new PIXI.Container();
        
        this.worldContainer.addChild(this.territoriesContainer);
        this.worldContainer.addChild(this.wallsContainer);
        this.worldContainer.addChild(this.trailsContainer);
        this.worldContainer.addChild(this.playersContainer);
        this.worldContainer.addChild(this.particlesContainer);
        
        // Enable z-ordering for players container
        this.playersContainer.sortableChildren = true;
        
        this.app.stage.addChild(this.worldContainer);
        this.app.stage.addChild(this.minimapContainer);
        
        // Draw world boundary
        this.worldBoundary = new PIXI.Graphics();
        this.worldContainer.addChildAt(this.worldBoundary, 0);
        this.drawWorldBoundary();
        
        // Draw grid
        this.gridGraphics = new PIXI.Graphics();
        this.worldContainer.addChildAt(this.gridGraphics, 1);
        
        // Pre-allocate particles
        for (let i = 0; i < this.maxParticles; i++) {
            const p = new PIXI.Graphics();
            p.visible = false;
            this.particlesContainer.addChild(p);
            this.particlePool.push({
                graphic: p,
                x: 0, y: 0, vx: 0, vy: 0,
                life: 0, maxLife: 0, size: 0, color: 0
            });
        }
        
        this.setupControls();
        this.updateViewportSize();
        
        window.addEventListener('resize', () => this.updateViewportSize());
        
        // Start render loop
        this.app.ticker.add((ticker) => this.gameLoop(ticker));
    }
    
    updateViewportSize() {
        const minDim = Math.min(window.innerWidth, window.innerHeight);
        this.viewportSize = Math.min(MAX_VIEWPORT_SIZE, Math.max(MIN_VIEWPORT_SIZE, minDim * 0.8));
    }
    
    drawWorldBoundary() {
        this.worldBoundary.clear();
        
        // Outer glow
        this.worldBoundary.circle(0, 0, this.worldRadius + 20);
        this.worldBoundary.stroke({ width: 50, color: 0x00ffff, alpha: 0.1 });
        
        // Main boundary
        this.worldBoundary.circle(0, 0, this.worldRadius);
        this.worldBoundary.stroke({ width: 6, color: 0x00ffff, alpha: 0.5 });
    }
    
    drawGrid() {
        this.gridGraphics.clear();
        
        const gridStep = 200;
        const extent = this.worldRadius + 500;
        
        for (let x = -extent; x <= extent; x += gridStep) {
            this.gridGraphics.moveTo(x, -extent);
            this.gridGraphics.lineTo(x, extent);
        }
        for (let y = -extent; y <= extent; y += gridStep) {
            this.gridGraphics.moveTo(-extent, y);
            this.gridGraphics.lineTo(extent, y);
        }
        this.gridGraphics.stroke({ width: 1, color: 0x6496c8, alpha: 0.05 });
    }
    
    setupControls() {
        document.getElementById('startButton').addEventListener('click', () => this.startGame());
        document.getElementById('playAgainButton').addEventListener('click', () => this.restartGame());
        document.getElementById('respawnButton').addEventListener('click', () => this.respawn());
        document.getElementById('playerName').addEventListener('keypress', (e) => {
            if (e.key === 'Enter') this.startGame();
        });

        this.app.canvas.addEventListener('mousemove', (e) => this.handleMouseMove(e));
        this.app.canvas.addEventListener('mousedown', (e) => this.handleMouseDown(e));
        this.app.canvas.addEventListener('mouseup', (e) => this.handleMouseUp(e));
        this.app.canvas.addEventListener('contextmenu', (e) => e.preventDefault());

        this.app.canvas.addEventListener('touchstart', (e) => this.handleTouchStart(e), { passive: false });
        this.app.canvas.addEventListener('touchmove', (e) => this.handleTouchMove(e), { passive: false });
        this.app.canvas.addEventListener('touchend', (e) => this.handleTouchEnd(e), { passive: false });

        window.addEventListener('keydown', (e) => { if (e.code === 'Space') this.isBoosting = true; });
        window.addEventListener('keyup', (e) => { if (e.code === 'Space') this.isBoosting = false; });
        
        this.setupMobileButtons();
    }
    
    setupMobileButtons() {
        const boostBtn = document.getElementById('boostButton');
        const wallBtn = document.getElementById('wallButton');
        
        if (boostBtn) {
            boostBtn.addEventListener('touchstart', (e) => {
                e.preventDefault();
                e.stopPropagation();
                this.isBoosting = true;
                boostBtn.classList.add('active');
            }, { passive: false });
            
            boostBtn.addEventListener('touchend', (e) => {
                e.preventDefault();
                e.stopPropagation();
                this.isBoosting = false;
                boostBtn.classList.remove('active');
            }, { passive: false });
        }
        
        if (wallBtn) {
            wallBtn.addEventListener('touchstart', (e) => {
                e.preventDefault();
                e.stopPropagation();
                this.isPlacingWall = true;
                wallBtn.classList.add('active');
            }, { passive: false });
            
            wallBtn.addEventListener('touchend', (e) => {
                e.preventDefault();
                e.stopPropagation();
                this.isPlacingWall = false;
                wallBtn.classList.remove('active');
            }, { passive: false });
        }
    }

    handleMouseMove(e) {
        const rect = this.app.canvas.getBoundingClientRect();
        const dx = e.clientX - (rect.left + rect.width / 2);
        const dy = e.clientY - (rect.top + rect.height / 2);
        this.targetAngle = Math.atan2(dy, dx);
    }

    handleMouseDown(e) {
        e.preventDefault();
        if (e.button === 0) this.isBoosting = true;
        else if (e.button === 2) this.isPlacingWall = true;
    }

    handleMouseUp(e) {
        if (e.button === 0) this.isBoosting = false;
        else if (e.button === 2) this.isPlacingWall = false;
    }

    handleTouchStart(e) {
        e.preventDefault();
        for (const touch of e.changedTouches) {
            const target = document.elementFromPoint(touch.clientX, touch.clientY);
            if (target && (target.id === 'boostButton' || target.id === 'wallButton')) continue;
            if (this.touchId === null) {
                this.touchId = touch.identifier;
                this.updateTouchAngle(touch);
            }
        }
    }

    handleTouchMove(e) {
        e.preventDefault();
        for (const touch of e.changedTouches) {
            if (touch.identifier === this.touchId) {
                this.updateTouchAngle(touch);
            }
        }
    }

    handleTouchEnd(e) {
        e.preventDefault();
        for (const touch of e.changedTouches) {
            if (touch.identifier === this.touchId) {
                this.touchId = null;
            }
        }
    }

    updateTouchAngle(touch) {
        const rect = this.app.canvas.getBoundingClientRect();
        const dx = touch.clientX - (rect.left + rect.width / 2);
        const dy = touch.clientY - (rect.top + rect.height / 2);
        this.targetAngle = Math.atan2(dy, dx);
    }
    
    startGame() {
        this.playerName = document.getElementById('playerName').value.trim() || 'Player';
        document.getElementById('menuScreen').style.display = 'none';
        document.getElementById('gameScreen').style.display = 'block';
        document.getElementById('winScreen').style.display = 'none';
        document.getElementById('deathScreen').style.display = 'none';
        
        if (this.isMobile) {
            document.getElementById('mobileControls').style.display = 'flex';
        }
        
        this.gameActive = true;
        this.clearGameState();
        this.drawGrid();
        this.connect(this.playerName);
    }

    restartGame() {
        document.getElementById('winScreen').style.display = 'none';
        document.getElementById('deathScreen').style.display = 'none';
        document.getElementById('gameScreen').style.display = 'none';
        document.getElementById('menuScreen').style.display = 'flex';
        document.getElementById('mobileControls').style.display = 'none';
        this.gameActive = false;
        if (this.ws) { this.ws.close(); this.ws = null; }
        this.clearGameState();
    }

    respawn() {
        document.getElementById('deathScreen').style.display = 'none';
        if (this.ws) this.ws.close();
        this.clearGameState();
        setTimeout(() => this.connect(this.playerName), 300);
    }
    
    clearGameState() {
        this.players.clear();
        this.stateBuffers.clear();
        this.previousTerritories.clear();
        
        // Clear graphics
        this.territoryGraphics.forEach(g => g.destroy());
        this.territoryGraphics.clear();
        this.trailGraphics.forEach(g => g.destroy());
        this.trailGraphics.clear();
        this.wallGraphics.forEach(g => g.destroy());
        this.wallGraphics.clear();
        this.playerGraphics.forEach(g => g.destroy());
        this.playerGraphics.clear();
        this.playerNameTexts.forEach(t => t.destroy());
        this.playerNameTexts.clear();
        
        // Reset particles
        for (const p of this.particles) {
            p.graphic.visible = false;
            this.particlePool.push(p);
        }
        this.particles = [];
        
        this.cameraX = 0;
        this.cameraY = 0;
        this.isBoosting = false;
        this.isPlacingWall = false;
    }

    connect(name) {
        const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
        const wsUrl = window.location.hostname === 'localhost' 
            ? `${protocol}//localhost:8080/ws`
            : `${protocol}//${window.location.host}/ws`;
        this.ws = new WebSocket(wsUrl);

        this.ws.onopen = () => {
            this.ws.send(JSON.stringify({ type: 'join', name }));
        };

        this.ws.onmessage = (event) => {
            this.handleMessage(JSON.parse(event.data));
        };

        this.ws.onerror = console.error;
        this.ws.onclose = () => console.log('Disconnected');

        this.sendMovement();
    }

    sendMovement() {
        setInterval(() => {
            if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return;
            if (!this.playerId || !this.gameActive) return;

            this.ws.send(JSON.stringify({
                type: 'move',
                angle: this.targetAngle,
                boosting: this.isBoosting,
                placing_wall: this.isPlacingWall
            }));
        }, 16);
    }

    handleMessage(message) {
        switch (message.type) {
            case 'init':
                this.playerId = message.id;
                this.worldRadius = message.world_radius;
                this.wallPixelsPerPercent = message.wall_pixels_per_percent;
                this.players.set(this.playerId, message.player);
                this.cameraX = this.targetCameraX = message.player.x;
                this.cameraY = this.targetCameraY = message.player.y;
                this.targetAngle = message.player.angle;
                
                const buffer = new StateBuffer();
                buffer.push({
                    x: message.player.x,
                    y: message.player.y,
                    angle: message.player.angle,
                    isBoosting: message.player.is_boosting
                });
                this.stateBuffers.set(this.playerId, buffer);
                this.previousTerritories.set(this.playerId, message.player.territory);
                
                this.drawWorldBoundary();
                break;

            case 'state':
                // Full state update
                const newPlayers = new Map(Object.entries(message.players));
                this.processPlayerUpdates(newPlayers);
                break;
                
            case 'delta':
                // Delta update - merge into existing state
                this.processDeltaUpdate(message.players, message.removed);
                break;

            case 'player_left':
                this.removePlayer(message.id);
                break;

            case 'died':
                if (message.id === this.playerId) {
                    document.getElementById('deathReason').textContent = message.reason;
                    document.getElementById('deathScreen').style.display = 'flex';
                }
                break;

            case 'won':
                document.getElementById('winnerName').textContent = message.name;
                document.getElementById('winScreen').style.display = 'flex';
                break;
        }
    }
    
    processDeltaUpdate(deltas, removed) {
        // Remove players
        for (const id of removed) {
            this.removePlayer(id);
        }
        
        // Apply deltas
        for (const delta of deltas) {
            let player = this.players.get(delta.id);
            
            if (!player) {
                // New player from delta - need all fields
                player = {
                    id: delta.id,
                    name: delta.id, // Will be overwritten if name field exists
                    x: 0, y: 0, vx: 0, vy: 0, angle: 0,
                    color: 0, territory: 0, trail: [], alive: true,
                    is_boosting: false, is_placing_wall: false,
                    current_wall: [], wall_budget: 0, walls: [],
                    territories: [], kills: 0, trail_start_point: null
                };
            }
            
            // Apply delta fields
            if (delta.x !== undefined) player.x = delta.x;
            if (delta.y !== undefined) player.y = delta.y;
            if (delta.vx !== undefined) player.vx = delta.vx;
            if (delta.vy !== undefined) player.vy = delta.vy;
            if (delta.angle !== undefined) player.angle = delta.angle;
            if (delta.is_boosting !== undefined) player.is_boosting = delta.is_boosting;
            if (delta.is_placing_wall !== undefined) player.is_placing_wall = delta.is_placing_wall;
            if (delta.territory !== undefined) player.territory = delta.territory;
            if (delta.wall_budget !== undefined) player.wall_budget = delta.wall_budget;
            if (delta.kills !== undefined) player.kills = delta.kills;
            if (delta.trail !== undefined) player.trail = delta.trail;
            if (delta.trail_start_point !== undefined) player.trail_start_point = delta.trail_start_point;
            if (delta.current_wall !== undefined) player.current_wall = delta.current_wall;
            if (delta.walls !== undefined) player.walls = delta.walls;
            if (delta.territories !== undefined) player.territories = delta.territories;
            if (delta.alive !== undefined) player.alive = delta.alive;
            
            this.players.set(delta.id, player);
        }
        
        this.processPlayerUpdates(this.players);
    }
    
    processPlayerUpdates(newPlayers) {
        // Check for territory changes and emit particles
        newPlayers.forEach((player, id) => {
            const prevTerritory = this.previousTerritories.get(id) || player.territory;
            const territoryLost = prevTerritory - player.territory;
            
            if (territoryLost > 0.1 && id !== this.playerId) {
                const buffer = this.stateBuffers.get(id);
                if (buffer) {
                    const state = buffer.getInterpolatedState(performance.now() - INTERP_DELAY);
                    if (state) {
                        this.emitParticles(state.x, state.y, Math.min(15, Math.floor(territoryLost * 3)), {
                            color: 0xff4444,
                            speed: 4,
                            life: 40,
                            size: 5
                        });
                    }
                }
            }
            
            const territoryGained = player.territory - prevTerritory;
            if (territoryGained > 0.5 && id === this.playerId) {
                const buffer = this.stateBuffers.get(id);
                if (buffer) {
                    const state = buffer.getInterpolatedState(performance.now() - INTERP_DELAY);
                    if (state) {
                        this.emitParticles(state.x, state.y, Math.min(20, Math.floor(territoryGained * 2)), {
                            color: COLORS[player.color % COLORS.length],
                            speed: 3,
                            life: 35,
                            size: 4
                        });
                    }
                }
            }
            
            this.previousTerritories.set(id, player.territory);
        });
        
        // Update state buffers
        newPlayers.forEach((player, id) => {
            let buffer = this.stateBuffers.get(id);
            if (!buffer) {
                buffer = new StateBuffer();
                this.stateBuffers.set(id, buffer);
            }
            buffer.push({
                x: player.x,
                y: player.y,
                angle: player.angle,
                isBoosting: player.is_boosting
            });
        });
        
        // Remove old players
        this.stateBuffers.forEach((_, id) => {
            if (!newPlayers.has(id)) {
                this.removePlayer(id);
            }
        });
        
        this.players = newPlayers;
        
        const myPlayer = this.players.get(this.playerId);
        if (myPlayer) {
            // Use interpolated position for camera to avoid stuttering
            const buffer = this.stateBuffers.get(this.playerId);
            if (buffer) {
                const state = buffer.getInterpolatedState(performance.now() - INTERP_DELAY);
                if (state) {
                    this.targetCameraX = state.x;
                    this.targetCameraY = state.y;
                }
            }
            
            // Boost particles - emit to the sides for better visibility
            if (myPlayer.is_boosting) {
                const buffer = this.stateBuffers.get(this.playerId);
                if (buffer) {
                    const state = buffer.getInterpolatedState(performance.now() - INTERP_DELAY);
                    if (state) {
                        const displayAngle = state.visualAngle !== undefined ? state.visualAngle : state.angle;
                        const behindX = state.x - Math.cos(displayAngle) * 30;
                        const behindY = state.y - Math.sin(displayAngle) * 30;
                        
                        // Main trail particles
                        this.emitParticles(behindX, behindY, 1, {
                            color: 0xffaa00,
                            speed: 3,
                            life: 25,
                            size: 6,
                            spread: 0.8,
                            baseAngle: displayAngle + Math.PI
                        });
                        
                        // Side sparks - left (symmetrical with right)
                        const leftX = state.x - Math.cos(displayAngle) * 15 + Math.cos(displayAngle + Math.PI/2) * 12;
                        const leftY = state.y - Math.sin(displayAngle) * 15 + Math.sin(displayAngle + Math.PI/2) * 12;
                        this.emitParticles(leftX, leftY, 1, {
                            color: 0xffff00,
                            speed: 4,
                            life: 15,
                            size: 4,
                            spread: 0.6,
                            baseAngle: displayAngle + Math.PI + Math.PI * 0.2
                        });
                        
                        // Side sparks - right (symmetrical with left)
                        const rightX = state.x - Math.cos(displayAngle) * 15 + Math.cos(displayAngle - Math.PI/2) * 12;
                        const rightY = state.y - Math.sin(displayAngle) * 15 + Math.sin(displayAngle - Math.PI/2) * 12;
                        this.emitParticles(rightX, rightY, 1, {
                            color: 0xffff00,
                            speed: 4,
                            life: 15,
                            size: 4,
                            spread: 0.6,
                            baseAngle: displayAngle + Math.PI - Math.PI * 0.2
                        });
                    }
                }
            }
        }
        
        this.updateHUD();
    }
    
    removePlayer(id) {
        this.players.delete(id);
        this.stateBuffers.delete(id);
        this.previousTerritories.delete(id);
        
        if (this.territoryGraphics.has(id)) {
            this.territoryGraphics.get(id).destroy();
            this.territoryGraphics.delete(id);
        }
        if (this.trailGraphics.has(id)) {
            this.trailGraphics.get(id).destroy();
            this.trailGraphics.delete(id);
        }
        if (this.wallGraphics.has(id)) {
            this.wallGraphics.get(id).destroy();
            this.wallGraphics.delete(id);
        }
        if (this.playerGraphics.has(id)) {
            this.playerGraphics.get(id).destroy();
            this.playerGraphics.delete(id);
        }
        if (this.playerNameTexts.has(id)) {
            this.playerNameTexts.get(id).destroy();
            this.playerNameTexts.delete(id);
        }
    }
    
    emitParticles(x, y, count, options = {}) {
        const {
            color = 0x00ffff,
            speed = 2,
            spread = Math.PI * 2,
            baseAngle = 0,
            life = 30,
            size = 3
        } = options;
        
        for (let i = 0; i < count && this.particlePool.length > 0; i++) {
            const p = this.particlePool.pop();
            const angle = baseAngle + (Math.random() - 0.5) * spread;
            const spd = speed * (0.5 + Math.random() * 0.5);
            
            p.x = x;
            p.y = y;
            p.vx = Math.cos(angle) * spd;
            p.vy = Math.sin(angle) * spd;
            p.life = life + Math.random() * life * 0.5;
            p.maxLife = p.life;
            p.size = size * (0.5 + Math.random() * 0.5);
            p.color = color;
            p.graphic.visible = true;
            
            this.particles.push(p);
        }
    }

    updateHUD() {
        const myPlayer = this.players.get(this.playerId);
        if (!myPlayer) return;

        document.getElementById('playerScore').textContent = `${myPlayer.territory.toFixed(1)}%`;
        document.getElementById('wallBudget').textContent = `${Math.floor(myPlayer.wall_budget)}px`;
        
        const boostIndicator = document.getElementById('boostIndicator');
        if (boostIndicator) {
            boostIndicator.style.opacity = myPlayer.is_boosting ? '1' : '0.3';
        }

        const sorted = Array.from(this.players.values())
            .sort((a, b) => b.territory - a.territory)
            .slice(0, 8);

        document.getElementById('leaderboardList').innerHTML = sorted.map((player, i) => {
            const isMe = this.playerId === player.id;
            const color = COLOR_STRINGS[player.color % COLOR_STRINGS.length];
            const kills = player.kills || 0;
            return `
                <div class="leaderboard-entry ${isMe ? 'me' : ''}">
                    <div class="leaderboard-rank ${i < 3 ? 'top3' : ''}">#${i + 1}</div>
                    <div class="leaderboard-color" style="background: ${color}"></div>
                    <div class="leaderboard-name">${player.name}</div>
                    <div class="leaderboard-kills">${kills}</div>
                    <div class="leaderboard-score">${player.territory.toFixed(1)}%</div>
                </div>
            `;
        }).join('');
    }
    
    gameLoop(ticker) {
        if (!this.gameActive) return;
        
        const deltaTime = ticker.deltaMS;
        this.boostFlamePhase += deltaTime * 0.02;
        
        // Update camera
        const camStiffness = 0.08;
        const camDamping = 0.85;
        
        this.cameraVelX += (this.targetCameraX - this.cameraX) * camStiffness;
        this.cameraVelY += (this.targetCameraY - this.cameraY) * camStiffness;
        this.cameraVelX *= camDamping;
        this.cameraVelY *= camDamping;
        this.cameraX += this.cameraVelX;
        this.cameraY += this.cameraVelY;
        
        // Update particles
        for (let i = this.particles.length - 1; i >= 0; i--) {
            const p = this.particles[i];
            p.x += p.vx;
            p.y += p.vy;
            p.vx *= 0.96;
            p.vy *= 0.96;
            p.life--;
            
            if (p.life <= 0) {
                p.graphic.visible = false;
                this.particlePool.push(this.particles.splice(i, 1)[0]);
            }
        }
        
        this.render();
    }
    
    render() {
        const renderTime = performance.now() - INTERP_DELAY;
        const screenWidth = this.app.screen.width;
        const screenHeight = this.app.screen.height;
        const scale = Math.min(screenWidth, screenHeight) / this.viewportSize;
        
        // Position world container
        this.worldContainer.x = screenWidth / 2;
        this.worldContainer.y = screenHeight / 2;
        this.worldContainer.scale.set(scale);
        this.worldContainer.pivot.set(this.cameraX, this.cameraY);
        
        // Calculate viewport bounds in world coordinates (with padding)
        const viewportHalfWidth = (this.viewportSize / 2) * 1.2;
        const viewportHalfHeight = (this.viewportSize / 2) * 1.2;
        const viewMinX = this.cameraX - viewportHalfWidth;
        const viewMaxX = this.cameraX + viewportHalfWidth;
        const viewMinY = this.cameraY - viewportHalfHeight;
        const viewMaxY = this.cameraY + viewportHalfHeight;
        
        // Render all players with viewport culling
        this.players.forEach((player, id) => {
            // Check if player or their territory is potentially visible
            const isVisible = this.isInViewport(player, viewMinX, viewMaxX, viewMinY, viewMaxY);
            const isMe = id === this.playerId;
            
            // Always render self, cull others
            if (isMe || isVisible) {
                this.renderTerritory(player, id, viewMinX, viewMaxX, viewMinY, viewMaxY);
                this.renderWalls(player, id, viewMinX, viewMaxX, viewMinY, viewMaxY);
                this.renderTrail(player, id, renderTime);
                this.renderPlayer(player, id, renderTime);
            } else {
                // Hide graphics for off-screen players
                this.hidePlayerGraphics(id);
            }
        });
        
        // Render particles (only visible ones)
        for (const p of this.particles) {
            if (p.x < viewMinX || p.x > viewMaxX || p.y < viewMinY || p.y > viewMaxY) {
                p.graphic.visible = false;
                continue;
            }
            p.graphic.visible = true;
            const alpha = p.life / p.maxLife;
            p.graphic.clear();
            p.graphic.circle(0, 0, p.size * (0.3 + alpha * 0.7));
            p.graphic.fill({ color: p.color, alpha: alpha * 0.9 });
            p.graphic.x = p.x;
            p.graphic.y = p.y;
        }
        
        // Render minimap
        this.renderMinimap(renderTime);
    }
    
    // Check if a player or their content is potentially in viewport
    isInViewport(player, viewMinX, viewMaxX, viewMinY, viewMaxY) {
        // Check player position
        if (player.x >= viewMinX && player.x <= viewMaxX && 
            player.y >= viewMinY && player.y <= viewMaxY) {
            return true;
        }
        
        // Check if any territory might be visible
        if (player.territories) {
            for (const territory of player.territories) {
                for (const p of territory) {
                    if (p.x >= viewMinX && p.x <= viewMaxX && 
                        p.y >= viewMinY && p.y <= viewMaxY) {
                        return true;
                    }
                }
            }
        }
        
        // Check trail
        if (player.trail) {
            for (const p of player.trail) {
                if (p.x >= viewMinX && p.x <= viewMaxX && 
                    p.y >= viewMinY && p.y <= viewMaxY) {
                    return true;
                }
            }
        }
        
        return false;
    }
    
    // Hide all graphics for a player
    hidePlayerGraphics(id) {
        const territory = this.territoryGraphics.get(id);
        if (territory) territory.clear();
        
        const walls = this.wallGraphics.get(id);
        if (walls) walls.clear();
        
        const trail = this.trailGraphics.get(id);
        if (trail) trail.clear();
        
        const player = this.playerGraphics.get(id);
        if (player) player.visible = false;
        
        const nameText = this.playerNameTexts.get(id);
        if (nameText) nameText.visible = false;
    }
    
    renderTerritory(player, id, viewMinX, viewMaxX, viewMinY, viewMaxY) {
        let graphics = this.territoryGraphics.get(id);
        if (!graphics) {
            graphics = new PIXI.Graphics();
            this.territoriesContainer.addChild(graphics);
            this.territoryGraphics.set(id, graphics);
        }
        
        graphics.clear();
        
        if (!player.territories || player.territories.length === 0) return;
        
        const color = COLORS[player.color % COLORS.length];
        
        for (const territory of player.territories) {
            if (territory.length < 3) continue;
            
            // Draw smooth polygon using bezier curves
            this.drawSmoothPolygon(graphics, territory, color, 0.2, 3);
        }
    }
    
    drawSmoothPolygon(graphics, points, color, fillAlpha, strokeWidth) {
        if (points.length < 3) return;
        
        // Use simple polygon to avoid rendering artifacts on hard edges
        // Draw fill first
        graphics.poly(points.map(p => ({ x: p.x, y: p.y })));
        graphics.fill({ color: color, alpha: fillAlpha });
        
        // Draw stroke separately with rounded joins to avoid black lines
        graphics.poly(points.map(p => ({ x: p.x, y: p.y })));
        graphics.stroke({ width: strokeWidth, color: color, alpha: 1, join: 'round', cap: 'round' });
    }
    
    renderWalls(player, id, viewMinX, viewMaxX, viewMinY, viewMaxY) {
        let graphics = this.wallGraphics.get(id);
        if (!graphics) {
            graphics = new PIXI.Graphics();
            this.wallsContainer.addChild(graphics);
            this.wallGraphics.set(id, graphics);
        }
        
        graphics.clear();
        
        const color = COLORS[player.color % COLORS.length];
        
        // Completed walls
        for (const wall of player.walls) {
            if (wall.length < 2) continue;
            this.drawSmoothLine(graphics, wall, color, 8, 1);
        }
        
        // Current wall
        if (player.current_wall && player.current_wall.length >= 2) {
            this.drawSmoothLine(graphics, player.current_wall, color, 6, 0.7);
        }
    }
    
    drawSmoothLine(graphics, points, color, width, alpha) {
        if (points.length < 2) return;
        
        graphics.moveTo(points[0].x, points[0].y);
        
        if (points.length === 2) {
            graphics.lineTo(points[1].x, points[1].y);
        } else {
            for (let i = 1; i < points.length - 1; i++) {
                const xc = (points[i].x + points[i + 1].x) / 2;
                const yc = (points[i].y + points[i + 1].y) / 2;
                graphics.quadraticCurveTo(points[i].x, points[i].y, xc, yc);
            }
            graphics.lineTo(points[points.length - 1].x, points[points.length - 1].y);
        }
        
        graphics.stroke({ width: width, color: color, alpha: alpha, cap: 'round', join: 'round' });
    }
    
    renderTrail(player, id, renderTime) {
        let graphics = this.trailGraphics.get(id);
        if (!graphics) {
            graphics = new PIXI.Graphics();
            this.trailsContainer.addChild(graphics);
            this.trailGraphics.set(id, graphics);
        }
        
        graphics.clear();
        
        if (!player.trail || player.trail.length < 2) return;
        
        const color = COLORS[player.color % COLORS.length];
        const buffer = this.stateBuffers.get(id);
        const state = buffer ? buffer.getInterpolatedState(renderTime) : null;
        
        const isMe = id === this.playerId;
        const size = isMe ? 22 : 18;
        
        // Trail start connection
        if (player.trail_start_point) {
            graphics.moveTo(player.trail_start_point.x, player.trail_start_point.y);
            graphics.lineTo(player.trail[0].x, player.trail[0].y);
            graphics.stroke({ width: 5, color: color, alpha: 0.6, cap: 'round' });
        }
        
        // Build complete trail including smooth connection to player
        let fullTrail = [...player.trail];
        
        if (state && fullTrail.length > 0) {
            // Use the smooth visual angle for the connection
            const displayAngle = state.visualAngle !== undefined ? state.visualAngle : state.angle;
            
            // Calculate where the trail should connect (back of player)
            const boostMultiplier = player.is_boosting ? 1.5 : 1.0;
            const playerOffsetX = Math.cos(displayAngle) * (size * 0.8 * boostMultiplier);
            const playerOffsetY = Math.sin(displayAngle) * (size * 0.8 * boostMultiplier);
            
            // Back of the player sprite
            const backX = state.x + playerOffsetX - Math.cos(displayAngle) * (size * 0.6);
            const backY = state.y + playerOffsetY - Math.sin(displayAngle) * (size * 0.6);
            
            // Add interpolated connection point to make trail smooth
            fullTrail.push({ x: backX, y: backY });
        }
        
        // Draw the complete trail as one smooth line
        if (fullTrail.length >= 2) {
            this.drawSmoothLine(graphics, fullTrail, color, 7, 1);
        }
    }
    
    renderPlayer(player, id, renderTime) {
        let graphics = this.playerGraphics.get(id);
        if (!graphics) {
            graphics = new PIXI.Graphics();
            this.playersContainer.addChild(graphics);
            this.playerGraphics.set(id, graphics);
        }
        
        // Make sure graphics are visible (may have been hidden by viewport culling)
        graphics.visible = true;
        
        let nameText = this.playerNameTexts.get(id);
        if (!nameText) {
            nameText = new PIXI.Text({
                text: player.name,
                style: {
                    fontFamily: 'Exo 2, sans-serif',
                    fontSize: 13,
                    fontWeight: 'bold',
                    fill: 0xffffff
                }
            });
            nameText.anchor.set(0.5, 1);
            this.playersContainer.addChild(nameText);
            this.playerNameTexts.set(id, nameText);
        }
        
        // Make sure name is visible
        nameText.visible = true;
        
        const buffer = this.stateBuffers.get(id);
        const state = buffer ? buffer.getInterpolatedState(renderTime) : null;
        if (!state) return;
        
        const color = COLORS[player.color % COLORS.length];
        const isMe = id === this.playerId;
        const size = isMe ? 22 : 18;
        
        // Use visualAngle for smoother rotation display
        const displayAngle = state.visualAngle !== undefined ? state.visualAngle : state.angle;
        
        graphics.clear();
        
        // Offset player forward significantly so it's in front of trail
        const boostMultiplier = player.is_boosting ? 1.5 : 1.0;
        const offsetX = Math.cos(displayAngle) * (size * 0.8 * boostMultiplier);
        const offsetY = Math.sin(displayAngle) * (size * 0.8 * boostMultiplier);
        
        // Position and rotate
        graphics.x = state.x + offsetX;
        graphics.y = state.y + offsetY;
        graphics.rotation = displayAngle;
        graphics.zIndex = 1000; // Ensure player is on top
        
        // Body (draw first, below flame)
        graphics.moveTo(size, 0);
        graphics.lineTo(-size * 0.7, -size * 0.55);
        graphics.lineTo(-size * 0.5, 0);
        graphics.lineTo(-size * 0.7, size * 0.55);
        graphics.closePath();
        graphics.fill({ color: color });
        
        // Highlight
        graphics.moveTo(size * 0.5, 0);
        graphics.lineTo(-size * 0.15, -size * 0.2);
        graphics.lineTo(-size * 0.15, size * 0.2);
        graphics.closePath();
        graphics.fill({ color: 0xffffff, alpha: 0.6 });
        
        // Boost flame (draw on top)
        if (player.is_boosting) {
            const flameLength = size * 1.3 + Math.sin(this.boostFlamePhase * 3) * 8;
            graphics.moveTo(-size * 0.4, -size * 0.25);
            graphics.lineTo(-flameLength, 0);
            graphics.lineTo(-size * 0.4, size * 0.25);
            graphics.closePath();
            graphics.fill({ color: 0xffb400, alpha: 0.9 });
            
            // Inner flame
            const innerLength = flameLength * 0.6;
            graphics.moveTo(-size * 0.4, -size * 0.15);
            graphics.lineTo(-innerLength, 0);
            graphics.lineTo(-size * 0.4, size * 0.15);
            graphics.closePath();
            graphics.fill({ color: 0xffff00, alpha: 0.8 });
        }
        
        // Name
        nameText.text = player.name;
        nameText.x = state.x + offsetX;
        nameText.y = state.y + offsetY - size - 8;
    }
    
    renderMinimap(renderTime) {
        // Clear and redraw minimap
        this.minimapContainer.removeChildren();
        
        const screenWidth = this.app.screen.width;
        const screenHeight = this.app.screen.height;
        const size = Math.min(120, Math.min(screenWidth, screenHeight) * 0.15);
        const x = screenWidth - size - 12;
        const y = screenHeight - size - 12;
        const scale = size / (this.worldRadius * 2);
        
        // Background
        const bg = new PIXI.Graphics();
        bg.circle(x + size / 2, y + size / 2, size / 2);
        bg.fill({ color: 0x000000, alpha: 0.7 });
        bg.stroke({ width: 2, color: 0x00ffff, alpha: 0.4 });
        this.minimapContainer.addChild(bg);
        
        // Create mask
        const mask = new PIXI.Graphics();
        mask.circle(x + size / 2, y + size / 2, size / 2 - 2);
        mask.fill({ color: 0xffffff });
        this.minimapContainer.addChild(mask);
        
        const content = new PIXI.Container();
        content.mask = mask;
        this.minimapContainer.addChild(content);
        
        // Territories
        this.players.forEach((player) => {
            if (!player.territories) return;
            const color = COLORS[player.color % COLORS.length];
            
            const territoryGraphics = new PIXI.Graphics();
            for (const territory of player.territories) {
                if (territory.length < 3) continue;
                
                territoryGraphics.moveTo(
                    x + size / 2 + territory[0].x * scale,
                    y + size / 2 + territory[0].y * scale
                );
                for (let i = 1; i < territory.length; i++) {
                    territoryGraphics.lineTo(
                        x + size / 2 + territory[i].x * scale,
                        y + size / 2 + territory[i].y * scale
                    );
                }
                territoryGraphics.closePath();
            }
            territoryGraphics.fill({ color: color, alpha: 0.5 });
            content.addChild(territoryGraphics);
        });
        
        // Player dot
        const myBuffer = this.stateBuffers.get(this.playerId);
        const myState = myBuffer ? myBuffer.getInterpolatedState(renderTime) : null;
        if (myState) {
            const dot = new PIXI.Graphics();
            dot.circle(x + size / 2 + myState.x * scale, y + size / 2 + myState.y * scale, 4);
            dot.fill({ color: 0xffffff });
            content.addChild(dot);
        }
    }
}

const game = new Game();
