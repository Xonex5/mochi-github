.pragma library

// `at`, in seconds since 1970, in a few words as of `now`, in milliseconds.
function ago(at, now) {
    const minutes = Math.floor((now / 1000 - at) / 60);
    if (minutes < 1)
        return "just now";
    if (minutes < 60)
        return `${minutes} min ago`;
    const hours = Math.floor(minutes / 60);
    return hours < 24 ? `${hours} h ago` : `${Math.floor(hours / 24)} d ago`;
}
