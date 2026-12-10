

var nowURL = new URL(window.location.href);
var serviceAddressHost = nowURL.host;
var serviceProtocol = nowURL.protocol;
var serviceOrigin = serviceProtocol + "//" + serviceAddressHost + "/";

Object.defineProperty(window, 'original_website_url_str', {
    get: function() {
        return window.location.href.substring(serviceOrigin.length);
    }
});

Object.defineProperty(window, 'original_website_url', {
    get: function() {
        return new URL(original_website_url_str);
    }
});

Object.defineProperty(window, 'original_website_host', {
    get: function() {
        var h = original_website_url_str.substring(original_website_url_str.indexOf("://") + "://".length);
        return h.split('/')[0];
    }
});

Object.defineProperty(window, 'original_website_host_with_schema', {
    get: function() {
        return original_website_url_str.substring(0, original_website_url_str.indexOf("://")) + "://" + original_website_host + "/";
    }
});

function restoreAddressEncodings(text, from, to) {
    return text.replaceAll(from, to)
               .replaceAll(encodeURI(from), encodeURI(to))
               .replaceAll(encodeURIComponent(from), encodeURIComponent(to));
}

function rewriteAddress(relativePath) {
    if (relativePath == null) return null;

    let relativePath_str = "";
    if (relativePath instanceof URL) {
        relativePath_str = relativePath.href;
    } else {
        relativePath_str = relativePath.toString();
    }

    try {
      if (/^(blob|data|about|javascript|mailto|tel|sms|chrome|edge|chrome-extension|moz-extension):/i.test(relativePath_str))
        return relativePath_str;
    } catch {

        return relativePath_str;
    }

    var pathAfterAdd = "";

    try {

        let startWithLs = [serviceOrigin, serviceAddressHost + "/", serviceAddressHost]

        startWithLs.forEach(x => {
            if (relativePath_str.startsWith(x)) relativePath_str = relativePath_str.substring(x.length);
        });

        startWithLs.forEach(x => {
            x = "/" + x;
            if (relativePath_str.startsWith(x)) relativePath_str = relativePath_str.substring(x.length);
        });

        let enhancedStartRm = [original_website_host_with_schema.substring(0, original_website_host_with_schema.length - 1), original_website_host]

        enhancedStartRm.forEach(x => {
            x = "/" + x;
            if (relativePath_str.startsWith(x)) relativePath_str = relativePath_str.substring(x.length);
        });
    } catch {

    }
    try {
        var absolutePath = new URL(relativePath_str, original_website_url_str).href;

        absolutePath = restoreAddressEncodings(absolutePath, window.location.href, original_website_url_str);
        absolutePath = restoreAddressEncodings(absolutePath, serviceAddressHost, original_website_host);

        absolutePath = serviceOrigin + absolutePath;

        absolutePath = pathAfterAdd + absolutePath;

        return absolutePath;
    } catch (e) {
        return relativePath_str;
    }
}

function extractSourceAddress(url) {
    if (url == null) return null;
    if (url.startsWith(serviceOrigin)) return url.substring(serviceOrigin.length);
    return url;
}

function installNetworkHooks() {

    var originalOpen = XMLHttpRequest.prototype.open;
    var originalFetch = window.fetch;
    XMLHttpRequest.prototype.open = function (method, url, async, user, password) {

        // 显式写回 arguments：非严格模式下形参与 arguments 是双向映射，
        // 直接改 url 也能生效，但一旦被加上 "use strict"（或经严格模式打包器
        // 处理）映射即断开，改写会静默失效。写 arguments[1] 在两种模式下都成立。
        arguments[1] = rewriteAddress(url);

        return originalOpen.apply(this, arguments);
    };

    window.fetch = function (input, init) {
        var url;
        if (typeof input === 'string') {
            url = input;
        } else if (input instanceof Request) {
            url = input.url;
        } else {
            url = input;
        }

        url = rewriteAddress(url);

        if (typeof input === 'string') {
            return originalFetch(url, init);
        } else {
            const newRequest = new Request(url, input);
            return originalFetch(newRequest, init);
        }
    };

}

function installWindowOpenHook() {
    const originalOpen = window.open;

    window.open = function (url, name, specs) {
        let modifiedUrl = rewriteAddress(url);
        return originalOpen.call(window, modifiedUrl, name, specs);
    };

}

function installAppendChildHook() {
    const originalAppendChild = Node.prototype.appendChild;
    Node.prototype.appendChild = function (child) {
        try {
            if (child.src) {
                child.src = rewriteAddress(child.src);
            }
            if (child.href) {
                child.href = rewriteAddress(child.href);
            }
        } catch {

        }
        return originalAppendChild.call(this, child);
    };
}

function installElementPropertyHooks() {
    const originalSetAttribute = HTMLElement.prototype.setAttribute;
    HTMLElement.prototype.setAttribute = function (name, value) {
        if (name == "src" || name == "href" || name == "action") {
            value = rewriteAddress(value);
        }
        originalSetAttribute.call(this, name, value);
    };

    const originalGetAttribute = HTMLElement.prototype.getAttribute;
    HTMLElement.prototype.getAttribute = function (name) {
        const val = originalGetAttribute.call(this, name);
        if (name == "src" || name == "href" || name == "action") {
            return extractSourceAddress(val);
        }
        return val;
    };

    const setList = [
        [HTMLAnchorElement, "href"],
        [HTMLScriptElement, "src"],
        [HTMLImageElement, "src"],

        [HTMLLinkElement, "href"],
        [HTMLIFrameElement, "src"],
        [HTMLVideoElement, "src"],
        [HTMLAudioElement, "src"],
        [HTMLSourceElement, "src"],

        [HTMLObjectElement, "data"],
        [HTMLFormElement, "action"],
    ];

    for (const [whichElement, whichProperty] of setList) {
        if (!whichElement || !whichElement.prototype) continue;
        const descriptor = Object.getOwnPropertyDescriptor(whichElement.prototype, whichProperty);
        if (!descriptor) continue;

        Object.defineProperty(whichElement.prototype, whichProperty, {
            get: function () {
                const real = descriptor.get.call(this);
                return extractSourceAddress(real);
            },
            set: function (val) {
                descriptor.set.call(this, rewriteAddress(val));
            },
            configurable: true,
        });

    }

}

class LocationFacade {
    constructor(originalLocation) {
        this.originalLocation = originalLocation;
    }

    reload(forcedReload) {
        this.originalLocation.reload(forcedReload);
    }

    replace(url) {
        this.originalLocation.replace(rewriteAddress(url));
    }

    assign(url) {
        this.originalLocation.assign(rewriteAddress(url));
    }

    get href() {
        return original_website_url_str;
    }

    set href(url) {
        this.originalLocation.href = rewriteAddress(url);
    }

    get protocol() {
        return original_website_url.protocol;
    }

    set protocol(value) {
        original_website_url.protocol = value;
        this.originalLocation.href = serviceOrigin + original_website_url.href;
    }

    get host() {
        return original_website_url.host;
    }

    set host(value) {
        original_website_url.host = value;
        this.originalLocation.href = serviceOrigin + original_website_url.href;
    }

    get hostname() {
        return original_website_url.hostname;
    }

    set hostname(value) {
        original_website_url.hostname = value;
        this.originalLocation.href = serviceOrigin + original_website_url.href;
    }

    get port() {
        return original_website_url.port;
    }

    set port(value) {
        original_website_url.port = value;
        this.originalLocation.href = serviceOrigin + original_website_url.href;
    }

    get pathname() {
        return original_website_url.pathname;
    }

    set pathname(value) {
        original_website_url.pathname = value;
        this.originalLocation.href = serviceOrigin + original_website_url.href;
    }

    get search() {
        return original_website_url.search;
    }

    set search(value) {
        original_website_url.search = value;
        this.originalLocation.href = serviceOrigin + original_website_url.href;
    }

    get hash() {
        return original_website_url.hash;
    }

    set hash(value) {
        original_website_url.hash = value;
        this.originalLocation.href = serviceOrigin + original_website_url.href;
    }

    get origin() {
        return original_website_url.origin;
    }

    toString() {
        return this.originalLocation.href;
    }
}

function installLocationFacade(obj) {
    Object.defineProperty(obj, '__location__shadow__', {
        get: function () {
            return new LocationFacade(window.location);
        },
        set: function (url) {
            window.location.href = rewriteAddress(url);
        }
    });
}

function installDocumentLocationFacade() {
    // document.URL 在 DOM 中是只读属性（原型上只有 getter）。
    // 此处只覆盖 getter 让它返回原始站点地址；不再定义 setter——
    // 原 setter 里执行 document.URL = ... 会再次进入自身，无限递归直至
    // RangeError（实测约 3100 层）。不定义 setter 时，赋值在非严格模式下
    // 静默忽略、严格模式下抛 TypeError，与原生 DOM 行为一致。
    Object.defineProperty(document, 'URL', {
        get: function () {
            return original_website_url_str;
        },
        configurable: true,
    });
    installLocationFacade(document);
}

function installWindowLocationFacade() {
    installLocationFacade(window);
}

function installSafeLocationFallback() {

    Object.defineProperty(Object.prototype, '__location__shadow__', {
        get: function () {

            return this == null ? undefined : this.location;
        },
        set: function (value) {
            if (this != null) this.location = value;
        },
        configurable: true,
        enumerable: false
    });

}

function removeSourcePrefix(url, href) {
    if (url.startsWith("/" + href)) url = url.substring(("/" + href).length);
    if (url.startsWith("/" + href.substring(0, href.length - 1))) url = url.substring(("/" + href).length - 1);
    return url;
}

function installHistoryHooks() {
    const originalPushState = History.prototype.pushState;
    const originalReplaceState = History.prototype.replaceState;

    History.prototype.pushState = function (state, title, url) {
        if (!url) return;

        url = removeSourcePrefix(url, original_website_url.href);

        var u = rewriteAddress(url);
        return originalPushState.apply(this, [state, title, u]);
    };

    History.prototype.replaceState = function (state, title, url) {
        if (!url) return;

        let url_str = url.toString();

        url_str = removeSourcePrefix(url_str, original_website_url.href);

        if (url_str.startsWith("/" + original_website_url.href.replace("://", ":/"))) url_str = url_str.substring(("/" + original_website_url.href.replace("://", ":/")).length);
        if (url_str.startsWith("/" + original_website_url.href.substring(0, original_website_url.href.length - 1).replace("://", ":/"))) url_str = url_str.substring(("/" + original_website_url.href).replace("://", ":/").length - 1);

        var u = rewriteAddress(url_str);

        return originalReplaceState.apply(this, [state, title, u]);
    };

}

const rawGetAttr = Element.prototype.getAttribute;
const rawSetAttr = Element.prototype.setAttribute;

function observePageChanges() {
    const observer = new MutationObserver(function (mutations) {

        const seen = new Set();
        for (const m of mutations) {
            if (m.type === "childList") {

                m.addedNodes.forEach(node => traverseAndRewrite(node, seen));
            } else if (m.type === "attributes" && !seen.has(m.target)) {

                seen.add(m.target);
                rewriteElementAddresses(m.target);
            }
        }
    });

    observer.observe(document.documentElement, {
        childList: true,
        subtree: true,
        attributes: true,

        attributeFilter: ["src", "href", "action", "formaction", "srcset", "imagesrcset", "poster", "data", "integrity"]
    });
}

function rewriteElementAddresses(el) {
    stripIntegrityAttributes(el);
    toAbsoluteElementAddresses(el);
}

function traverseAndRewrite(node, seen) {

    if (!(node instanceof HTMLElement)) return;
    seen = seen || new Set();
    if (!seen.has(node)) { seen.add(node); rewriteElementAddresses(node); }
    node.querySelectorAll("*").forEach(child => {
        if (!seen.has(child)) { seen.add(child); rewriteElementAddresses(child); }
    });
}

function rewriteAttribute(element, name, converter) {
    if (!element.hasAttribute(name)) return;

    const raw = rawGetAttr.call(element, name);

    let newVal;
    try {
        newVal = converter(raw);
    } catch (e) {
        return;
    }

    if (newVal == null || newVal === raw) return;

    rawSetAttr.call(element, name, newVal);
}

function rewriteSrcset(srcset) {

    const isWebSocketUrl = c => c.trim() === "";

    const n = srcset.length;
    const out = [];
    let i = 0;

    while (i < n) {

        while (i < n && (isWebSocketUrl(srcset[i]) || srcset[i] === ",")) i++;
        if (i >= n) break;

        let j = i;
        while (j < n && !isWebSocketUrl(srcset[j])) j++;
        let url = srcset.slice(i, j);
        let desc = "";

        if (url.endsWith(",")) {

            url = url.replace(/,+$/, "");
        } else {

            let k = srcset.indexOf(",", j);
            if (k === -1) k = n;
            desc = srcset.slice(j, k).trim();
            j = k + 1;
        }

        out.push(desc ? rewriteAddress(url) + " " + desc : rewriteAddress(url));
        i = j;
    }

    return out.join(", ");
}

function toAbsoluteElementAddresses(element) {

    if (!(element instanceof HTMLElement)) return;
    const tag = element.tagName;

    rewriteAttribute(element, "href", rewriteAddress);

    rewriteAttribute(element, "src", rewriteAddress);

    if (tag === "FORM") rewriteAttribute(element, "action", rewriteAddress);

    if (tag === "BUTTON" || tag === "INPUT") rewriteAttribute(element, "formaction", rewriteAddress);

    if (tag === "IMG" || tag === "SOURCE") rewriteAttribute(element, "srcset", rewriteSrcset);

    if (tag === "LINK") rewriteAttribute(element, "imagesrcset", rewriteSrcset);

    if (tag === "VIDEO") rewriteAttribute(element, "poster", rewriteAddress);

    if (tag === "OBJECT") rewriteAttribute(element, "data", rewriteAddress);
}

function stripIntegrityAttributes(element) {
    if (element.hasAttribute('integrity')) {
        element.removeAttribute('integrity');
    }
}

function toAbsoluteDescendantAddresses() {
    for (var ele of document.querySelectorAll('*')) {
        stripIntegrityAttributes(ele);
        toAbsoluteElementAddresses(ele);
    }
}

function rewriteScriptContent() {
    var scripts = document.getElementsByTagName('script');
    for (var i = 0; i < scripts.length; i++) {
        toAbsoluteElementAddresses(scripts[i]);
    }
    setTimeout(rewriteScriptContent, 3000);
}

installNetworkHooks();
installWindowOpenHook();
installElementPropertyHooks();
installAppendChildHook();
installDocumentLocationFacade();
installWindowLocationFacade();
installSafeLocationFallback();
installHistoryHooks();

window.addEventListener('load', () => {
    toAbsoluteDescendantAddresses();
    observePageChanges();
    rewriteScriptContent();
});

window.addEventListener('error', event => {
    var element = event.target || event.srcElement;
    if (element.tagName === 'SCRIPT') {
        if (element.alreadyChanged) {
            return;
        }

        stripIntegrityAttributes(element);
        toAbsoluteElementAddresses(element);

        var newScript = document.createElement("script");
        newScript.src = element.src;
        newScript.async = element.async;
        newScript.defer = element.defer;
        newScript.alreadyChanged = true;

        document.head.appendChild(newScript);

    }
}, true);

