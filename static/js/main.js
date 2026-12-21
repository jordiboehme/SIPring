/**
 * SIPring - Main JavaScript
 */

(function() {
    'use strict';

    // ==========================================================================
    // Theme Management
    // ==========================================================================

    const THEME_KEY = 'sipring-theme';

    function getStoredTheme() {
        return localStorage.getItem(THEME_KEY);
    }

    function setStoredTheme(theme) {
        localStorage.setItem(THEME_KEY, theme);
    }

    function getPreferredTheme() {
        const stored = getStoredTheme();
        if (stored) {
            return stored;
        }
        return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
    }

    function setTheme(theme) {
        document.documentElement.setAttribute('data-theme', theme);

        // Update toggle label if it exists
        const label = document.querySelector('.theme-toggle-label');
        if (label) {
            label.textContent = theme === 'light' ? 'Light Mode' : 'Dark Mode';
        }
    }

    function toggleTheme() {
        const current = document.documentElement.getAttribute('data-theme') || 'dark';
        const newTheme = current === 'light' ? 'dark' : 'light';
        setTheme(newTheme);
        setStoredTheme(newTheme);
    }

    // Apply theme immediately on load (before DOM ready) to prevent flash
    setTheme(getPreferredTheme());

    // Listen for system theme changes
    window.matchMedia('(prefers-color-scheme: light)').addEventListener('change', (e) => {
        if (!getStoredTheme()) {
            setTheme(e.matches ? 'light' : 'dark');
        }
    });

    // Expose toggle function globally
    window.toggleTheme = toggleTheme;

    // ==========================================================================
    // Toast Notifications
    // ==========================================================================

    const toastContainer = document.createElement('div');
    toastContainer.className = 'toast-container';
    toastContainer.setAttribute('role', 'status');
    document.body.appendChild(toastContainer);

    function showToast(message, type = 'success', duration = type === 'error' ? 6000 : 3000) {
        const toast = document.createElement('div');
        toast.className = `toast toast-${type}`;

        const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
        const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
        use.setAttribute('href', `#icon-${type === 'success' ? 'check' : 'alert'}`);
        svg.appendChild(use);

        const span = document.createElement('span');
        span.className = 'toast-message';
        span.textContent = message;

        toast.append(svg, span);
        toastContainer.appendChild(toast);

        setTimeout(() => {
            toast.classList.add('toast-out');
            setTimeout(() => toast.remove(), 300);
        }, duration);
    }

    window.showToast = showToast;

    // ==========================================================================
    // Sidebar Toggle (Mobile)
    // ==========================================================================

    const sidebar = document.querySelector('.sidebar');
    const sidebarToggle = document.querySelector('.sidebar-toggle');
    const sidebarOverlay = document.querySelector('.sidebar-overlay');

    function setMobileMenu(open) {
        sidebar.classList.toggle('mobile-open', open);
        sidebarToggle.setAttribute('aria-expanded', open);
    }

    if (sidebarToggle && sidebar) {
        sidebarToggle.addEventListener('click', () => {
            setMobileMenu(!sidebar.classList.contains('mobile-open'));
        });
    }

    if (sidebarOverlay && sidebar) {
        sidebarOverlay.addEventListener('click', () => {
            setMobileMenu(false);
        });
    }

    // Close sidebar on escape key
    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && sidebar && sidebar.classList.contains('mobile-open')) {
            setMobileMenu(false);
            sidebarToggle.focus();
        }
    });

    // ==========================================================================
    // Copy to Clipboard
    // ==========================================================================

    // Browsers offer navigator.clipboard only on HTTPS and localhost,
    // but SIPring mostly runs on plain HTTP in the local network.
    async function writeClipboard(text) {
        if (navigator.clipboard) {
            return navigator.clipboard.writeText(text);
        }
        const focused = document.activeElement;
        const area = document.createElement('textarea');
        area.value = text;
        area.className = 'sr-only';
        document.body.appendChild(area);
        area.select();
        const copied = document.execCommand('copy');
        area.remove();
        if (focused) focused.focus();
        if (!copied) throw new Error('Copy was refused');
    }

    function copyToClipboard(text, button) {
        if (button.classList.contains('copied')) return;
        writeClipboard(text).then(() => {
            const originalHtml = button.innerHTML;
            button.innerHTML = '<svg><use href="#icon-check"></use></svg>';
            button.classList.add('copied');
            showToast('Copied to clipboard');

            setTimeout(() => {
                button.innerHTML = originalHtml;
                button.classList.remove('copied');
            }, 2000);
        }).catch(() => {
            showToast('Failed to copy', 'error');
        });
    }

    window.copyToClipboard = copyToClipboard;

    // ==========================================================================
    // Ring Actions
    // ==========================================================================

    async function triggerRing(url, button) {
        const originalHtml = button.innerHTML;
        button.innerHTML = '<svg><use href="#icon-bell"></use></svg> Ringing...';
        button.disabled = true;

        try {
            const response = await fetch(url);
            const data = await response.json().catch(() => ({}));
            if (!response.ok) {
                throw new Error(data.detail || `Request failed (${response.status})`);
            }
            button.innerHTML = `<svg><use href="#icon-check"></use></svg> ${data.status || 'Done'}`;
            showToast(data.message || data.status || 'Ring triggered');
            refreshActiveRings();
        } catch (error) {
            button.innerHTML = '<svg><use href="#icon-alert"></use></svg> Error';
            showToast(error.message || 'Failed to trigger ring', 'error');
        } finally {
            setTimeout(() => {
                button.innerHTML = originalHtml;
                button.disabled = false;
            }, 3000);
        }
    }

    window.triggerRing = triggerRing;

    // ==========================================================================
    // Test Ring
    // ==========================================================================

    async function testRing(configId, button) {
        const originalHtml = button.innerHTML;
        button.innerHTML = '<svg><use href="#icon-test"></use></svg> Testing...';
        button.disabled = true;

        try {
            const response = await fetch(`/api/configs/${configId}/test`, { method: 'POST' });
            const data = await response.json().catch(() => ({}));
            if (!response.ok) {
                throw new Error(data.detail || `Request failed (${response.status})`);
            }
            button.innerHTML = `<svg><use href="#icon-check"></use></svg> ${data.result || 'Done'}`;
            showToast(data.result ? `Test result: ${data.result}` : 'Test completed');
        } catch (error) {
            button.innerHTML = '<svg><use href="#icon-alert"></use></svg> Error';
            showToast(error.message || 'Test failed', 'error');
        } finally {
            setTimeout(() => {
                button.innerHTML = originalHtml;
                button.disabled = false;
            }, 3000);
        }
    }

    window.testRing = testRing;

    // ==========================================================================
    // Clone Config
    // ==========================================================================

    function cloneConfig(configId) {
        fetch(`/api/configs/${configId}/clone`, { method: 'POST' })
            .then(response => {
                if (response.ok) {
                    return response.json();
                } else {
                    throw new Error('Failed to clone configuration');
                }
            })
            .then(data => {
                showToast('Configuration cloned');
                window.location.href = `/config/${data.slug || data.id}/edit`;
            })
            .catch(error => {
                showToast(error.message, 'error');
            });
    }

    window.cloneConfig = cloneConfig;

    // ==========================================================================
    // Delete Config
    // ==========================================================================

    function deleteConfig(configId, name) {
        if (!confirm(`Delete configuration "${name}"?\n\nThis action cannot be undone.`)) {
            return;
        }

        fetch(`/api/configs/${configId}`, { method: 'DELETE' })
            .then(response => {
                if (response.ok) {
                    showToast('Configuration deleted');
                    window.location.href = '/';
                } else {
                    throw new Error('Failed to delete configuration');
                }
            })
            .catch(error => {
                showToast(error.message, 'error');
            });
    }

    window.deleteConfig = deleteConfig;

    // ==========================================================================
    // Action Button Delegation
    // ==========================================================================

    document.addEventListener('click', (e) => {
        const el = e.target.closest('[data-action]');
        if (!el) return;
        const d = el.dataset;
        switch (d.action) {
            case 'ring':
            case 'cancel':
                triggerRing(d.url, el);
                break;
            case 'test':
                testRing(d.configId, el);
                break;
            case 'clone':
                cloneConfig(d.configId);
                break;
            case 'delete':
                deleteConfig(d.configId, d.configName);
                break;
            case 'copy':
                copyToClipboard(d.copyText, el);
                break;
        }
    });

    // ==========================================================================
    // Live Ring Status Polling
    // ==========================================================================

    const POLL_INTERVAL_MS = 2500;

    function updateRingIndicators(active) {
        document.querySelectorAll('[data-config-card]').forEach(card => {
            const ringing = Object.prototype.hasOwnProperty.call(active, card.dataset.configId);
            const ringBadge = card.querySelector('[data-ring-badge]');
            const idleBadge = card.querySelector('[data-idle-badge]');
            const cancelBtn = card.querySelector('[data-action="cancel"]');
            if (ringBadge) ringBadge.hidden = !ringing;
            if (idleBadge) idleBadge.hidden = ringing;
            if (cancelBtn) cancelBtn.hidden = !ringing;
        });
        const counter = document.querySelector('[data-active-count]');
        const count = Object.keys(active).length;
        if (counter) counter.textContent = count;
        document.querySelectorAll('[data-active-only]').forEach(el => {
            el.hidden = count === 0;
        });
        const message = document.querySelector('[data-active-message]');
        if (message) message.textContent = `${count} ring${count === 1 ? '' : 's'} currently active`;
    }

    async function refreshActiveRings() {
        try {
            const response = await fetch('/api/active-rings');
            if (!response.ok) return;
            const data = await response.json();
            updateRingIndicators(data.active || {});
        } catch (error) {
            // Server unreachable; leave the UI as-is and retry on the next tick.
        }
    }

    if (document.querySelector('[data-config-card]')) {
        setInterval(() => {
            if (!document.hidden) refreshActiveRings();
        }, POLL_INTERVAL_MS);
    }

    // ==========================================================================
    // Form Handling
    // ==========================================================================

    const configForm = document.getElementById('configForm');

    function clearFieldErrors(form) {
        form.querySelectorAll('.form-error').forEach(el => el.remove());
        form.querySelectorAll('[aria-invalid]').forEach(el => {
            el.removeAttribute('aria-invalid');
            el.removeAttribute('aria-describedby');
        });
    }

    // Shows each message below its field. Returns the messages without a field.
    function showFieldErrors(form, details) {
        const rest = [];
        let first = null;
        details.forEach(({ loc, msg }) => {
            const name = loc[loc.length - 1];
            const field = form.querySelector(`.form-control[name="${CSS.escape(name)}"]`);
            if (!field) {
                rest.push(`${name}: ${msg}`);
                return;
            }
            const error = document.createElement('div');
            error.className = 'form-error';
            error.id = `${name}-error`;
            error.textContent = msg;
            field.setAttribute('aria-invalid', 'true');
            field.setAttribute('aria-describedby', error.id);
            field.after(error);
            first = first || field;
        });
        if (first) first.focus();
        return rest;
    }

    if (configForm) {
        configForm.addEventListener('submit', async (e) => {
            e.preventDefault();

            const form = e.target;
            const submitBtn = form.querySelector('button[type="submit"]');
            const originalHtml = submitBtn.innerHTML;

            submitBtn.disabled = true;
            submitBtn.innerHTML = 'Saving...';
            clearFieldErrors(form);

            const data = {
                name: form.name.value,
                slug: form.slug.value || null,
                sip_user: form.sip_user.value,
                sip_server: form.sip_server.value,
                sip_port: parseInt(form.sip_port.value),
                caller_name: form.caller_name.value,
                caller_user: form.caller_user.value,
                ring_duration: parseFloat(form.ring_duration.value),
                overlap_behavior: form.overlap_behavior.value,
                local_port: parseInt(form.local_port.value),
                enabled: form.enabled.value === 'true'
            };

            const isEdit = form.dataset.configId;
            const url = isEdit ? `/api/configs/${form.dataset.configId}` : '/api/configs';
            const method = isEdit ? 'PUT' : 'POST';

            try {
                const response = await fetch(url, {
                    method: method,
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify(data)
                });

                if (response.ok) {
                    showToast(isEdit ? 'Configuration updated' : 'Configuration created');
                    window.location.href = '/';
                } else {
                    const error = await response.json();
                    if (Array.isArray(error.detail)) {
                        const rest = showFieldErrors(form, error.detail);
                        if (rest.length) showToast(rest.join(', '), 'error');
                    } else {
                        showToast(error.detail || 'Failed to save configuration', 'error');
                    }
                    submitBtn.disabled = false;
                    submitBtn.innerHTML = originalHtml;
                }
            } catch (error) {
                showToast('Failed to save configuration: ' + error.message, 'error');
                submitBtn.disabled = false;
                submitBtn.innerHTML = originalHtml;
            }
        });
    }

    // ==========================================================================
    // Event Log Filtering & Pagination
    // ==========================================================================

    function filterEvents() {
        const range = document.getElementById('filter-range').value;
        const configId = document.getElementById('filter-config').value;
        const result = document.getElementById('filter-result').value;
        const triggerType = document.getElementById('filter-type').value;

        const params = new URLSearchParams();
        if (range) params.set('range', range);
        if (configId) params.set('config_id', configId);
        if (result) params.set('result', result);
        if (triggerType) params.set('trigger_type', triggerType);

        window.location.href = '/events?' + params.toString();
    }

    window.filterEvents = filterEvents;

    function loadPage(offset) {
        const params = new URLSearchParams(window.location.search);
        params.set('offset', offset);
        window.location.href = '/events?' + params.toString();
    }

    window.loadPage = loadPage;

    // ==========================================================================
    // Keyboard Shortcuts
    // ==========================================================================

    document.addEventListener('keydown', (e) => {
        // Alt+N: New configuration
        if (e.altKey && e.key === 'n') {
            e.preventDefault();
            window.location.href = '/config/new';
        }

        // Alt+D: Dashboard
        if (e.altKey && e.key === 'd') {
            e.preventDefault();
            window.location.href = '/';
        }
    });

    // ==========================================================================
    // Local Timezone Conversion
    // ==========================================================================

    document.querySelectorAll('time[datetime]').forEach(el => {
        const d = new Date(el.getAttribute('datetime'));
        if (!isNaN(d)) {
            const pad = n => String(n).padStart(2, '0');
            el.textContent = d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate())
                + ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes()) + ':' + pad(d.getSeconds());
        }
    });

    // ==========================================================================
    // Active Nav Item
    // ==========================================================================

    const currentPath = window.location.pathname;
    const navItems = document.querySelectorAll('.sidebar-nav-item');

    navItems.forEach(item => {
        const href = item.getAttribute('href');
        if (href === currentPath || (href === '/' && currentPath === '/')) {
            item.classList.add('active');
        } else if (href !== '/' && currentPath.startsWith(href)) {
            item.classList.add('active');
        }
    });

})();
