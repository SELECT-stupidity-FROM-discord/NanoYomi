package eu.kanade.tachiyomi.network.interceptor

import okhttp3.Interceptor
import okhttp3.OkHttpClient
import okhttp3.Response
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds

class RateLimitInterceptor(
    private val host: String?,
    private val permits: Int,
    private val period: Duration,
) : Interceptor {

    private val requestQueue = ArrayDeque<Long>(permits)
    private val semaphore = Semaphore(permits)
    private val periodMillis = period.inWholeMilliseconds

    override fun intercept(chain: Interceptor.Chain): Response {
        val request = chain.request()
        if (host != null && request.url.host != host) return chain.proceed(request)
        semaphore.acquire()
        try {
            waitUntilAllowed()
            return chain.proceed(request)
        } finally {
            semaphore.release()
        }
    }

    @Synchronized
    private fun waitUntilAllowed() {
        requestQueue.addLast(System.currentTimeMillis())
        if (requestQueue.size > permits) requestQueue.removeFirst()
        val oldest = requestQueue.first()
        val wait = periodMillis - (System.currentTimeMillis() - oldest)
        if (wait > 0) TimeUnit.MILLISECONDS.sleep(wait)
    }
}

fun OkHttpClient.Builder.rateLimit(
    permits: Int,
    period: Long = 1,
    unit: TimeUnit = TimeUnit.SECONDS,
): OkHttpClient.Builder = rateLimit(permits, unit.toMillis(period).milliseconds)

fun OkHttpClient.Builder.rateLimit(
    permits: Int,
    period: Duration = 1.seconds,
): OkHttpClient.Builder {
    interceptors().add(RateLimitInterceptor(null, permits, period))
    return this
}
