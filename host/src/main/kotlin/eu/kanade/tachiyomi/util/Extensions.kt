package eu.kanade.tachiyomi.util

import kotlinx.coroutines.suspendCancellableCoroutine
import rx.Observable
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

suspend fun <T : Any> Observable<T>.awaitSingle(): T = suspendCancellableCoroutine { cont ->
    val sub = subscribe(
        { cont.resume(it) },
        { cont.resumeWithException(it) },
    )
    cont.invokeOnCancellation { sub.unsubscribe() }
}
